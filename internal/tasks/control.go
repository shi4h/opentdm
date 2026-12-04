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

// Pause 与批量暂停共用调度边界；重复暂停等待同一次落盘结果，不重复取消传输。
func (m *Manager) Pause(id string) ActionResult {
	m.mu.Lock()
	results, waits := m.pauseTargetsLocked([]string{id}, true)
	m.mu.Unlock()
	if flight := waits[0]; flight != nil {
		<-flight.done
		return flight.result
	}
	return results[0].ActionResult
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
	return m.recoverReserved(item, record)
}

// probeRecovery 复用新增准备额度，单项与多批恢复总共最多四路；退出能取消排队和真实网络。
func (m *Manager) probeRecovery(record Record) (transfer.Metadata, error) {
	select {
	case m.addSlots <- struct{}{}:
		defer func() { <-m.addSlots }()
	case <-m.ctx.Done():
		return transfer.Metadata{}, m.ctx.Err()
	}
	// 额度与取消同时就绪时仍检查退出，避免退出后启动新的源探测。
	if err := m.ctx.Err(); err != nil {
		return transfer.Metadata{}, err
	}
	if record.HuggingFace != nil {
		return m.hf.Revalidate(m.ctx, *record.HuggingFace, m.engine)
	}
	return m.engine.Probe(m.ctx, record.URL)
}

// recoverReserved 只处理已在锁内取得 checking 身份的任务；单项与批量共享全部断点和版本校验。
func (m *Manager) recoverReserved(item *task, record Record) ActionResult {
	expectedState := record.State
	meta, err := m.probeRecovery(record)
	m.mu.Lock()
	defer m.mu.Unlock()
	defer func() { item.operation = "" }()
	if m.closing || m.ctx.Err() != nil {
		return ActionResult{Error: "正在停止任务，未继续下载"}
	}
	if err == nil {
		// 固定 HF 身份已校验时允许 CDN 更换校验器；普通旧任务仍严格比较原 HTTP 版本。
		checkRecord := record
		if record.HuggingFace != nil && record.Meta.CanResume() == meta.CanResume() {
			checkRecord.Meta.Validator = meta.Validator
		}
		err = transfer.AtStage("校验恢复条件", validateResume(checkRecord, meta))
	}
	if err != nil {
		return m.recoveryFailureLocked(item, expectedState, "探测下载源", err)
	}
	// 用户处理目标冲突后再次继续，应清除上一轮拒绝原因，不能在成功回执中残留旧错误。
	item.notice = ""
	if err := m.reconcile(item); err != nil {
		return m.recoveryFailureLocked(item, expectedState, "核对分块", err)
	}
	// 旧无版本布局可能已经混拼；先拒绝并保留现场，不能在 Restart 中直接截掉用户断点。
	if err := transfer.ValidateRecovery(record.Meta, item.progress.Snapshot()); err != nil {
		return m.recoveryFailureLocked(item, expectedState, "校验恢复条件", err)
	}
	// 没有版本标识时同长度不代表同内容；保留任务身份，完整重下而不跨会话拼接。
	downloaded := downloadedBytes(item.progress)
	if !meta.CanResume() && downloaded > 0 && downloaded < meta.Size {
		if err := transfer.Restart(filepath.Join(m.store.directory, "chunks", record.ID), item.progress); err != nil {
			return m.recoveryFailureLocked(item, expectedState, "准备重下", err)
		}
		item.notice = "下载源不支持安全断点续传，本次从头下载。"
	}
	// 已完整的块无需跨会话拼接新字节；即使无 Range，合并失败重试也应保留整份下载结果。
	if downloaded == meta.Size {
		item.notice = "分块已完整，本次重新合并文件。"
	}
	previousMeta := item.record.Meta
	if record.HuggingFace != nil {
		meta.Filename = record.Meta.Filename
		item.record.Meta = meta
	}
	item.record.State = "queued"
	if err := m.saveLocked(); err != nil {
		item.record.State = expectedState
		item.record.Meta = previousMeta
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
