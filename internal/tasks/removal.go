package tasks

import (
	"errors"
	"path/filepath"
	"strings"
	"sync"
)

type removalFlight struct {
	done   chan struct{}
	result ActionResult
}
type removalWork struct {
	index  int
	item   *task
	done   chan struct{}
	flight *removalFlight
}

// confirmAddLocked 旧回执只能引用仍存在且未删除的任务；删除与新增返回交错也不能复活陈旧身份。
func (m *Manager) confirmAddLocked(result AddResult) AddResult {
	if result.ID == "" {
		return result
	}
	item := m.findLocked(result.ID)
	if item == nil || item.record.Removing {
		return AddResult{Field: "form", Error: "该任务正在删除或已删除；需要重新下载时请创建新提交"}
	}
	return result
}

// confirmBatchResult 对最后返回时的任务事实重新核对，避免部分条目先被删除而批次仍在等待其他来源。
func (m *Manager) confirmBatchResult(result BatchAddResult) BatchAddResult {
	m.mu.Lock()
	defer m.mu.Unlock()
	result = cloneBatchResult(result)
	result.Accepted, result.Rejected = 0, 0
	for index := range result.Items {
		row := &result.Items[index]
		if row.ID != "" {
			checked := m.confirmAddLocked(AddResult{ID: row.ID})
			if checked.Error != "" {
				row.ID, row.Filename, row.Field, row.Error = "", "", checked.Field, checked.Error
			}
		}
		if row.ID != "" {
			result.Accepted++
		} else {
			result.Rejected++
		}
	}
	return result
}

// reserveRemovalLocked 持锁预留整组删除身份并一次保存意图；保存失败不取消网络、不清理任何文件。
func (m *Manager) reserveRemovalLocked(ids []string) ([]ControlItemResult, []removalWork, map[int]*removalFlight) {
	results := make([]ControlItemResult, len(ids))
	waits := make(map[int]*removalFlight)
	var work []removalWork
	previous := make(map[*task]bool)
	// 删除凭据有容量上限；先计入已预约清理，避免并发批次清完文件后才发现无法保存凭据。
	reserved := len(m.store.deleted)
	for _, item := range m.tasks {
		if item.record.Removing {
			reserved++
		}
	}
	for index, id := range ids {
		results[index].ID = id
		item := m.findLocked(id)
		if item == nil {
			if m.deletedIDs[id] {
				results[index].Notice = "任务已删除，最终文件仍保留。"
			} else {
				results[index].Error = "任务不存在，未执行清理"
			}
			continue
		}
		// 重复删除共用同一工作；恢复／暂停校验仍在处理时明确拒绝，不与它们争用写入者。
		if item.removal != nil {
			waits[index] = item.removal
			continue
		}
		if item.operation != "" && item.operation != "removeFailed" {
			results[index].Error = "任务正在处理其他操作，请等待后重试删除"
			continue
		}
		if !item.record.Removing && reserved >= 100000 {
			results[index].Error = "删除回执达到当前存储上限，未开始删除"
			continue
		}
		if !item.record.Removing {
			reserved++
		}
		previous[item] = item.record.Removing
		item.record.Removing, item.operation = true, "removing"
		work = append(work, removalWork{index: index, item: item, done: item.done})
	}
	if len(work) == 0 {
		return results, work, waits
	}
	// 删除意图必须先落盘；重启才知道缺失分块是未完成的清理，而非可以继续的下载。
	if err := m.saveLocked(); err != nil {
		for _, entry := range work {
			entry.item.record.Removing, entry.item.operation = previous[entry.item], ""
			if previous[entry.item] {
				entry.item.operation = "removeFailed"
			}
			results[entry.index].Error = "删除意图保存失败，未清理文件：" + publicError(err)
		}
		return results, nil, waits
	}
	// 只有持久化成功才取消活动与合并写入，所有目标在此之前已经被调度保护。
	for index := range work {
		entry := &work[index]
		entry.flight = &removalFlight{done: make(chan struct{})}
		entry.item.removal = entry.flight
		if entry.item.cancel != nil {
			entry.item.cancel()
		} else {
			entry.done = nil
		}
	}
	return results, work, waits
}

// removeTargetsLocked 接收持有的管理锁并释放；最多四个清理执行者，整个批次已计入退出等待。
func (m *Manager) removeTargetsLocked(ids []string) BatchControlResult {
	results, work, waits := m.reserveRemovalLocked(ids)
	m.mu.Unlock()
	queue := make(chan removalWork, len(work))
	for _, entry := range work {
		queue <- entry
	}
	close(queue)
	var workers sync.WaitGroup
	for range min(4, len(work)) {
		workers.Go(func() {
			for entry := range queue {
				results[entry.index].ActionResult = m.finishRemoval(entry)
			}
		})
	}
	workers.Wait()
	// 等待旧批次的结果不再改任务事实，故在锁外等待，退出和旧执行者不会被阻塞。
	for index, flight := range waits {
		<-flight.done
		results[index].ActionResult = flight.result
	}
	return BatchControlResult{Items: results}
}

// finishRemoval 等待所有写入者退出，只清理内部块；记录删除失败时保留持久标记供下一次重试。
func (m *Manager) finishRemoval(entry removalWork) ActionResult {
	if entry.done != nil {
		<-entry.done
	}
	m.mu.Lock()
	plan := m.cleanupPlanLocked(entry.item)
	var err error
	if m.closing || m.storageError != "" {
		err = errors.New("应用正在退出或任务库不可写；待清理记录已保留，请重启后重试删除")
	}
	m.mu.Unlock()
	// 文件清理不占管理锁；只使用持锁时捕获的所有权范围，其他任务仍能更新状态。
	if err == nil {
		err = cleanChunks(plan)
	}
	m.mu.Lock()
	defer m.mu.Unlock()
	if err == nil {
		err = m.commitRemovalLocked(entry.item)
	}
	result := ActionResult{Notice: "任务记录和临时分块已删除，最终文件仍保留。"}
	if err != nil {
		result = ActionResult{Error: "删除未完成：" + cleanupMessage(err)}
		entry.item.operation, entry.item.notice = "removeFailed", result.Error+"。可重试删除。"
	}
	// 同一删除的回执保持不可变；随后重复点击可重试失败，也可凭持久回执确认已删除。
	entry.item.removal = nil
	entry.flight.result = result
	close(entry.flight.done)
	return result
}

// commitRemovalLocked 原子保存移除记录和最小提交回执，失败恢复内存列表；绝不因清理完成就提前报成功。
func (m *Manager) commitRemovalLocked(item *task) error {
	original := m.tasks
	next := make([]*task, 0, len(original)-1)
	for _, other := range original {
		if other != item {
			next = append(next, other)
		}
	}
	receipt := deletedRecord{ID: item.record.ID, Submission: item.record.Submission}
	// 极端保存位置可能落在内部块目录：保留此最终路径保护，不能随任务记录消失而允许后续误删。
	final := filepath.Join(item.record.Directory, item.record.Meta.Filename)
	if pathWithin(filepath.Join(m.store.directory, "chunks"), final) {
		receipt.ProtectedFinal = final
	}
	oldDeleted := m.store.deleted
	m.store.deleted = append(append([]deletedRecord(nil), oldDeleted...), receipt)
	m.tasks = next
	if err := m.saveLocked(); err != nil {
		m.tasks, m.store.deleted = original, oldDeleted
		return errors.New("临时块已清理，但记录保存失败；待清理记录仍保留：" + publicError(err))
	}
	// 已确认保存之后才更新快速索引；旧在途新增回执还会在返回前核对真实记录。
	m.deletedIDs[receipt.ID], m.deletedSubmissions[receipt.Submission] = true, true
	delete(m.submissions, receipt.Submission)
	return nil
}

// pathWithin 只判断 Windows 大小写不敏感的字面边界，不将外部链接当作本应用所有权证明。
func pathWithin(parent, child string) bool {
	parent, child = strings.ToLower(filepath.Clean(parent)), strings.ToLower(filepath.Clean(child))
	return child == parent || strings.HasPrefix(child, parent+string(filepath.Separator))
}
