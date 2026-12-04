package tasks

type CredentialStatus struct {
	Configured bool   `json:"configured"`
	Error      string `json:"error"`
}

// HFTokenStatus 只返回是否有可读凭据，任何快照和绑定回执都不包含明文或部分 Token。
func (m *Manager) HFTokenStatus() CredentialStatus {
	token, err := m.vault.Read()
	if err != nil {
		return CredentialStatus{Error: err.Error()}
	}
	return CredentialStatus{Configured: token != ""}
}

// updateCredential 将密文写入纳入退出等待；磁盘操作不持任务管理锁，不阻塞其他下载快照。
func (m *Manager) updateCredential(action func() error, notice string) ActionResult {
	m.mu.Lock()
	if m.closing {
		m.mu.Unlock()
		return ActionResult{Error: "正在退出，未修改 HF 凭据"}
	}
	m.workers.Add(1)
	m.mu.Unlock()
	defer m.workers.Done()
	if err := action(); err != nil {
		return ActionResult{Error: err.Error()}
	}
	return ActionResult{Notice: notice}
}

// SaveHFToken 仅保护保存用户明确输入的凭据，不联网验证权限；失败任务仍由用户手动重试。
func (m *Manager) SaveHFToken(token string) ActionResult {
	return m.updateCredential(func() error { return m.vault.Set(token) }, "HF Token 已保存，后续来源请求使用新设置；失败任务请手动重试。")
}

// ClearHFToken 清除本 profile 的密文，已开始的响应可结束，后续来源请求匿名执行。
func (m *Manager) ClearHFToken() ActionResult {
	return m.updateCredential(m.vault.Clear, "HF Token 已清除，后续来源请求将匿名执行。")
}
