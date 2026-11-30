package tasks

import (
	"errors"
	"os"
	"path/filepath"

	"opentdm/internal/transfer"
)

// downloadedBytes 汇总已核对或实际写入的前缀，供恢复判断和速度基线使用。
func downloadedBytes(progress *transfer.Progress) int64 {
	var total int64
	for _, chunk := range progress.Snapshot() {
		total += chunk.Downloaded
	}
	return total
}

// findLocked 以稳定任务身份定位操作目标，避免列表筛选或顺序变化后操作另一任务。
func (m *Manager) findLocked(id string) *task {
	for _, item := range m.tasks {
		if item.record.ID == id {
			return item
		}
	}
	return nil
}

// reconcile 在没有该任务写入者时核对磁盘；缺失和长度变化反馈给用户，不按旧记录虚报进度。
func (m *Manager) reconcile(item *task) error {
	progress, changed, err := transfer.Reconcile(filepath.Join(m.store.directory, "chunks", item.record.ID), item.progress.Snapshot())
	if err != nil {
		return err
	}
	item.progress = progress
	if changed {
		item.notice = "已按实际分块修正进度；缺失或不足的部分将在继续后补下载。"
	}
	return nil
}

// Pause 取消单任务并等待网络、文件同步与任务保存；并发重复暂停等待同一结果，不额外派发工作。
func (m *Manager) Pause(id string) ActionResult {
	m.mu.Lock()
	item := m.findLocked(id)
	if item == nil || m.closing || m.storageError != "" {
		m.mu.Unlock()
		return ActionResult{Error: "任务不存在、正在退出或任务库不可写"}
	}
	if item.operation != "" && item.operation != "pausing" {
		m.mu.Unlock()
		return ActionResult{Error: "任务正在处理其他操作，请稍后重试"}
	}
	// 排队任务尚无工作线程，在调度锁内保存暂停，防止槽位释放时抢先开始传输。
	if item.record.State == "queued" || item.record.State == "paused" {
		previous := item.record.State
		item.record.State = "paused"
		if err := m.saveLocked(); err != nil {
			item.record.State = previous
			m.mu.Unlock()
			return ActionResult{Error: "暂停保存失败：" + publicError(err)}
		}
		m.mu.Unlock()
		return ActionResult{Notice: "任务已暂停。"}
	}
	if item.record.State != "downloading" {
		m.mu.Unlock()
		return ActionResult{Error: "当前状态不能暂停；合并中的任务请等待完成或使用保存退出"}
	}
	item.operation = "pausing"
	item.cancel()
	done := item.done
	m.mu.Unlock()
	<-done
	// 工作线程关闭 done 前完成保存；保存失败时返回错误，不能把停止网络当作安全暂停。
	m.mu.Lock()
	defer m.mu.Unlock()
	if m.storageError != "" {
		return ActionResult{Error: "传输已停止，但任务保存失败：" + m.storageError}
	}
	if item.record.State != "paused" {
		return ActionResult{Error: "未能暂停：" + item.record.Error}
	}
	return ActionResult{Notice: "任务已暂停，断点已保存。"}
}

// Resume 核对断点和源版本后才入队；校验期间占有操作身份并纳入退出等待，不占下载槽位。
func (m *Manager) Resume(id string) ActionResult {
	return m.recoverTask(id, "paused")
}

// Retry 复用失败任务及其有效分块，沿用继续的源校验、目标冲突和三任务调度规则。
func (m *Manager) Retry(id string) ActionResult {
	return m.recoverTask(id, "failed")
}

// recoverTask 在同一操作锁下接收继续或重试，网络等待不持锁，失败任务的再次校验错误也持久化。
func (m *Manager) recoverTask(id, expectedState string) ActionResult {
	m.mu.Lock()
	item := m.findLocked(id)
	if item == nil || m.closing || m.storageError != "" {
		m.mu.Unlock()
		return ActionResult{Error: "任务不存在、正在退出或任务库不可写"}
	}
	if item.operation != "" || item.record.State != expectedState {
		m.mu.Unlock()
		return ActionResult{Error: "当前任务状态不支持该操作，请等待当前操作完成"}
	}
	item.operation = "checking"
	m.workers.Add(1)
	record := item.record
	m.mu.Unlock()
	defer m.workers.Done()
	// 网络探测不持管理锁；其他任务和窗口继续响应，退出可通过全局上下文取消探测。
	meta, err := m.engine.Probe(m.ctx, record.URL)
	m.mu.Lock()
	defer m.mu.Unlock()
	defer func() { item.operation = "" }()
	if m.closing || m.ctx.Err() != nil {
		return ActionResult{Error: "正在停止任务，未继续下载"}
	}
	if err == nil {
		err = transfer.AtStage("校验恢复条件", validateResume(record, meta))
	}
	if err != nil {
		return m.recoveryFailureLocked(item, expectedState, "探测下载源", err)
	}
	// 用户处理目标冲突后再次继续，应清除上一轮拒绝原因，不能在成功回执中残留旧错误。
	item.notice = ""
	if err := m.reconcile(item); err != nil {
		return m.recoveryFailureLocked(item, expectedState, "核对分块", err)
	}
	// 没有版本标识时同长度不代表同内容；保留任务身份，完整重下而不跨会话拼接。
	downloaded := downloadedBytes(item.progress)
	if (!meta.Ranges || meta.Validator == "") && downloaded > 0 && downloaded < meta.Size {
		if err := transfer.Restart(filepath.Join(m.store.directory, "chunks", record.ID), item.progress); err != nil {
			return m.recoveryFailureLocked(item, expectedState, "准备重下", err)
		}
		item.notice = "下载源不支持安全断点续传，本次从头下载。"
	}
	// 已完整的块无需跨会话拼接新字节；即使无 Range，合并失败重试也应保留整份下载结果。
	if downloaded == meta.Size {
		item.notice = "分块已完整，本次重新合并文件。"
	}
	item.record.State = "queued"
	if err := m.saveLocked(); err != nil {
		item.record.State = expectedState
		return ActionResult{Error: "继续保存失败，尚未入队：" + publicError(err)}
	}
	item.operation = ""
	m.scheduleLocked()
	return ActionResult{Notice: item.notice}
}

// validateResume 拒绝已变化的源与目标冲突；即使分块全齐也不能覆盖退出后出现的完整文件。
func validateResume(record Record, meta transfer.Metadata) error {
	if meta.Size != record.Meta.Size || meta.Ranges != record.Meta.Ranges || meta.Validator != record.Meta.Validator {
		return errors.New("下载源大小、续传能力或版本已变化，已保留原分块，不能继续拼接")
	}
	if _, err := os.Lstat(filepath.Join(record.Directory, record.Meta.Filename)); err == nil {
		return errors.New("目标文件已存在，已保留目标和分块；请检查目标后再继续")
	} else if !errors.Is(err, os.ErrNotExist) {
		return err
	}
	return nil
}
