package transfer

// ChunkView 仅用于运行时详情；传输状态不写入断点库，重启不能伪造仍存活的连接。
type ChunkView struct {
	Chunk
	State        string `json:"state"`
	ResourceWait string `json:"resourceWait,omitempty"`
}

type DetailSnapshot struct {
	Chunks                   []ChunkView
	Downloaded               int64
	Retry                    RetryStatus
	Active, WaitingResources int
}

// setResourceWait 只登记实际额度或来源校验等待，不把等待中的工作线程算成正在传输。
func (p *Progress) setResourceWait(index int, reason string) {
	p.mu.Lock()
	defer p.mu.Unlock()
	if reason == "" {
		delete(p.resources, index)
		return
	}
	if p.resources == nil {
		p.resources = make(map[int]string)
	}
	p.resources[index] = reason
}

// Activity 返回工作分块与资源等待数量，包含请求、写入和同步工作，不冒充 TCP 连接监控。
func (p *Progress) Activity() (int, int) {
	p.mu.Lock()
	defer p.mu.Unlock()
	return max(0, len(p.active)-len(p.resources)), len(p.resources)
}

// setActive 标记一个分块工作线程的请求、写入及同步阶段，不表示建立了同等数量的 TCP 连接。
func (p *Progress) setActive(index int, active bool) {
	p.mu.Lock()
	defer p.mu.Unlock()
	if !active {
		delete(p.active, index)
		delete(p.resources, index)
		return
	}
	// 进入下一次尝试时同时撤销退避，防止同一块被展示为传输和等待两种状态。
	if p.active == nil {
		p.active = make(map[int]bool)
	}
	p.active[index] = true
	delete(p.retries, index)
}

// Details 在同一把锁内复制字节与工作状态；整体总量与分块表不会来自不同采样时刻。
func (p *Progress) Details() DetailSnapshot {
	p.mu.Lock()
	defer p.mu.Unlock()
	view := DetailSnapshot{Chunks: make([]ChunkView, len(p.chunks)), Retry: RetryStatus{Waiting: len(p.retries)}}
	for index, chunk := range p.chunks {
		state := "waiting"
		// 完整表示该块已同步成功；文件是否发布成功仍由任务的合并/完成状态决定。
		if chunk.Complete {
			state = "complete"
		} else if p.resources[index] != "" {
			state = "waitingResource"
			view.WaitingResources++
		} else if p.active[index] {
			state = "transferring"
			view.Active++
		} else if _, waiting := p.retries[index]; waiting {
			state = "retrying"
		}
		view.Chunks[index] = ChunkView{Chunk: chunk, State: state, ResourceWait: p.resources[index]}
		view.Downloaded += chunk.Downloaded
	}
	// 重试摘要也属于这次原子采样，不重复读取可能已进入下一轮尝试的状态。
	for _, retry := range p.retries {
		if view.Retry.At.IsZero() || retry.At.Before(view.Retry.At) {
			view.Retry.At, view.Retry.Attempt, view.Retry.Limit = retry.At, retry.Attempt, retry.Limit
		}
	}
	return view
}
