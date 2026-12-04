package tasks

import "opentdm/internal/transfer"

type DetailView struct {
	TaskView
	Chunks []transfer.ChunkView `json:"chunks"`
}

// taskView 将任务元数据与本次字节快照组合；仅传输阶段显示速率和剩余时间，合并不能冒充完成。
func taskView(item *task, downloaded int64, retry transfer.RetryStatus) TaskView {
	r := item.record
	view := TaskView{ID: r.ID, Filename: r.Meta.Filename, Directory: r.Directory, State: r.State, Size: r.Meta.Size, Downloaded: downloaded, Ranges: r.Meta.Ranges, Error: r.Error, Remaining: -1}
	view.Operation, view.Notice, view.Retry = item.operation, item.notice, retry
	view.Removing = r.Removing
	view.ErrorAt, view.ErrorStage = r.ErrorAt, r.ErrorStage
	view.ErrorChunk, view.ErrorAttempts = r.ErrorChunk, r.ErrorAttempts
	view.ErrorAttemptLimit = r.ErrorAttemptLimit
	view.Restart = !r.Meta.CanResume()
	view.Connections, view.RunningConnections = r.Connections, item.runningConnections
	view.ActiveTransfers, view.WaitingResources = item.progress.Activity()
	// 采样循环的上一轮速度可能仍非零；进入合并后必须立即撤掉传输速度和 ETA。
	if r.State == "downloading" {
		view.Speed = item.speed
		if view.Speed > 0 {
			view.Remaining = max(0, (view.Size-downloaded)/view.Speed)
		}
	}
	return view
}

// Details 只复制选中任务的完整分块；不让主列表为每个任务传输整张分块表。
func (m *Manager) Details(id string) *DetailView {
	m.mu.Lock()
	defer m.mu.Unlock()
	item := m.findLocked(id)
	if item == nil {
		return nil
	}
	// 管理锁保护任务状态与 progress 替换，进度锁保护分块；锁顺序与保存路径保持一致。
	progress := item.progress.Details()
	view := &DetailView{TaskView: taskView(item, progress.Downloaded, progress.Retry), Chunks: progress.Chunks}
	// 详情中的计数与分块状态必须来自同一次采样，不能重复读取造成数字相互矛盾。
	view.ActiveTransfers, view.WaitingResources = progress.Active, progress.WaitingResources
	for index := range view.Chunks {
		view.Chunks[index].State = detailChunkState(item, index, view.Chunks[index])
	}
	return view
}

// detailChunkState 将真实工作状态与任务停止原因合成展示；失败只标注实际报错块，其余标为已停止。
func detailChunkState(item *task, index int, chunk transfer.ChunkView) string {
	if chunk.Complete {
		return "complete"
	}
	// 校验与暂停中的字节仍是已落盘前缀，不能因为用户点击就提前宣称暂停成功。
	if item.operation == "checking" {
		return "checking"
	}
	if item.operation == "pausing" {
		return "stopping"
	}
	switch item.record.State {
	case "paused":
		return "paused"
	case "failed":
		if item.record.ErrorChunk == index+1 {
			return "failed"
		}
		return "stopped"
	default:
		return chunk.State
	}
}
