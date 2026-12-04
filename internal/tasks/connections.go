package tasks

import "opentdm/internal/transfer"

type ConnectionsRequest struct {
	ID          string `json:"id"`
	Connections int    `json:"connections"`
}

// SetConnections 只修改下次调度配置；下载线程使用已捕获的旧值，不取消请求、不重切或清空分块。
func (m *Manager) SetConnections(request ConnectionsRequest) ActionResult {
	if request.Connections < 1 || request.Connections > transfer.MaxConnections {
		return ActionResult{Error: "并发数必须是 1～32 的整数"}
	}
	m.mu.Lock()
	defer m.mu.Unlock()
	item := m.findLocked(request.ID)
	if item == nil || m.closing || m.storageError != "" {
		return ActionResult{Error: "任务不存在、正在退出或任务库不可写"}
	}
	if item.operation != "" || item.record.State == "merging" || item.record.State == "completed" {
		return ActionResult{Error: "当前任务状态不能修改并发设置"}
	}
	previous := item.record.Connections
	item.record.Connections = request.Connections
	// 保存失败撤销偏好变化，仍沿用原配置，不把可逆设置失败当成重新开始下载的理由。
	if err := m.saveLocked(); err != nil {
		item.record.Connections = previous
		return ActionResult{Error: "并发设置保存失败，仍沿用原值：" + publicError(err)}
	}
	if item.record.State == "downloading" {
		return ActionResult{Notice: "并发设置已保存，下次开始／继续生效；当前下载不变。"}
	}
	return ActionResult{Notice: "并发设置已保存，下次开始／继续使用新上限。"}
}
