package tasks

import "sync"

type BatchControlRequest struct {
	Action string   `json:"action"`
	IDs    []string `json:"ids"`
}
type ControlItemResult struct {
	ID string `json:"id"`
	ActionResult
}
type BatchControlResult struct {
	Items []ControlItemResult `json:"items"`
	Error string              `json:"error"`
}
type pauseFlight struct {
	done   chan struct{}
	result ActionResult
}
type recoveryWork struct {
	index  int
	item   *task
	record Record
}

// controlEnvelope 在任何状态改变前拒绝重复身份、非法动作和超出任务库容量的输入。
func controlEnvelope(request BatchControlRequest) bool {
	if request.Action != "Pause" && request.Action != "Resume" && request.Action != "Retry" && request.Action != "Remove" {
		return false
	}
	if len(request.IDs) == 0 || len(request.IDs) > 10000 {
		return false
	}
	seen := make(map[string]bool, len(request.IDs))
	// 重复身份不是两个目标，整批拒绝可避免回执条数与实际副作用不一致。
	for _, id := range request.IDs {
		if !safeID.MatchString(id) || seen[id] {
			return false
		}
		seen[id] = true
	}
	return true
}

// pauseTargetsLocked 先在同一次管理锁内处理全部目标，再允许工作线程释放槽位；排队项只保存一次。
func (m *Manager) pauseTargetsLocked(ids []string, allowPaused bool) ([]ControlItemResult, map[int]*pauseFlight) {
	results := make([]ControlItemResult, len(ids))
	waits := make(map[int]*pauseFlight)
	queued := make(map[int]*task)
	// 输出始终保持输入顺序；不存在或不适用的任务也必须有对应回执。
	for index, id := range ids {
		results[index].ID = id
		item := m.findLocked(id)
		if item == nil || m.closing || m.storageError != "" {
			results[index].Error = "任务不存在、正在退出或任务库不可写"
			continue
		}
		// 在途暂停共享完成事实，暂停后再继续不能改变已返回给重复等待者的结果。
		if item.pause != nil {
			waits[index] = item.pause
			continue
		}
		if item.operation != "" {
			results[index].Error = "任务正在处理其他操作，请稍后重试"
			continue
		}
		// 排队状态在仍持锁时变为暂停，因此任何活动任务结束都看不到未标记的选中队列项。
		switch item.record.State {
		case "queued":
			item.record.State = "paused"
			queued[index] = item
		case "downloading":
			waits[index] = m.startPauseLocked(item)
		case "paused":
			// 保留单项暂停既有的重复成功语义；批量混合状态明确指出此项无需再执行。
			if allowPaused {
				results[index].Notice = "任务已暂停。"
			} else {
				results[index].Error = "不适用：任务已经暂停"
			}
		default:
			results[index].Error = "不适用：只有排队或下载中的任务可以暂停"
		}
	}
	// 失败回滚仅涉及本次尚无写入者的排队项；活动任务仍须等引擎停止并独立保存后回执。
	if len(queued) > 0 {
		err := m.saveLocked()
		for index, item := range queued {
			// 未落盘时恢复调度事实，用户收到错误后仍可重试，不能留下虚假的已暂停状态。
			if err != nil {
				item.record.State = "queued"
				results[index].Error = "暂停保存失败：" + publicError(err)
			} else {
				results[index].Notice = "任务已暂停，断点已保存。"
			}
		}
	}
	return results, waits
}

// startPauseLocked 在取消前保存本轮完成通道，最多三个活动任务各有一个等待者；退出也等待该回执工作。
func (m *Manager) startPauseLocked(item *task) *pauseFlight {
	flight := &pauseFlight{done: make(chan struct{})}
	item.pause, item.operation = flight, "pausing"
	done := item.done
	item.cancel()
	// 只创建共用等待者，不在管理锁中等待传输，避免阻塞其他任务收尾和退出。
	m.workers.Go(func() {
		<-done
		m.mu.Lock()
		defer m.mu.Unlock()
		// 引擎关闭 done 前已停止写入并保存，不能将取消网络本身当作暂停成功。
		switch {
		case m.storageError != "":
			flight.result.Error = "传输已停止，但任务保存失败：" + m.storageError
		case item.record.State != "paused":
			flight.result.Error = "未能暂停：任务已结束或写入失败，请查看详情"
		default:
			flight.result.Notice = "任务已暂停，断点已保存。"
		}
		if item.operation == "pausing" {
			item.operation = ""
		}
		// 回执内容在关闭通道后不可变，即使用户马上继续，旧等待者仍获得本次暂停的真实结果。
		item.pause = nil
		close(flight.done)
	})
	return flight
}

// reserveRecoveryLocked 在批次接收时固定适用状态和操作身份，排队等待额度期间也拒绝单项竞争。
func (m *Manager) reserveRecoveryLocked(request BatchControlRequest, results []ControlItemResult) []recoveryWork {
	expected := "paused"
	if request.Action == "Retry" {
		expected = "failed"
	}
	var work []recoveryWork
	// 在源探测前认领整个集合，等待执行者的后续条目也不能被单项继续或重试插入。
	for index, id := range request.IDs {
		results[index].ID = id
		item := m.findLocked(id)
		if item == nil {
			results[index].Error = "任务不存在"
			continue
		}
		if item.operation != "" || item.record.State != expected {
			results[index].Error = "不适用：当前状态不支持该操作，或已有操作正在处理"
			continue
		}
		// 运行时预约不改库版本，崩溃重启仍按原有暂停／失败记录恢复。
		item.operation = "checking"
		work = append(work, recoveryWork{index: index, item: item, record: item.record})
	}
	return work
}

// ControlBatch 冻结输入并返回同序逐项结果；最多四批、每批四个执行者，实际源准备还受共享额度约束。
func (m *Manager) ControlBatch(request BatchControlRequest) BatchControlResult {
	request.IDs = append([]string(nil), request.IDs...)
	if !controlEnvelope(request) {
		return BatchControlResult{Error: "批量操作无效：请选择 1～10000 个不同任务及有效操作"}
	}
	// 数量上限同时约束等待中的批次；无合法状态的条目稍后逐项反馈。
	m.mu.Lock()
	if m.closing || m.storageError != "" || m.controlBatches >= 4 {
		m.mu.Unlock()
		return BatchControlResult{Error: "正在退出、任务库不可写或已有四批操作，请稍后核对状态再重试"}
	}
	// 注册与退出使用同一把锁，避免 Shutdown 已开始等待后再添加工作。
	m.controlBatches++
	m.workers.Add(1)
	defer func() { m.mu.Lock(); m.controlBatches--; m.mu.Unlock(); m.workers.Done() }()
	if request.Action == "Remove" {
		return m.removeTargetsLocked(request.IDs)
	}
	// 暂停必须一次预约全部目标，不能在锁外对每个 ID 顺序调用 Pause 造成补位抢跑。
	if request.Action == "Pause" {
		results, waits := m.pauseTargetsLocked(request.IDs, false)
		m.mu.Unlock()
		// 只有真实工作与保存结束才填充成功；等待时不阻挡来源、列表和其他任务。
		for index, flight := range waits {
			<-flight.done
			results[index].ActionResult = flight.result
		}
		return BatchControlResult{Items: results}
	}
	results := make([]ControlItemResult, len(request.IDs))
	work := m.reserveRecoveryLocked(request, results)
	m.mu.Unlock()
	// 队列容量受任务库上限限制，执行者固定四个；不为每个任务启动一个协程。
	queue := make(chan recoveryWork, len(work))
	for _, entry := range work {
		queue <- entry
	}
	close(queue)
	// 只为固定数量的执行者创建协程；剩余任务保留 checking 身份，退出时按同一路径清理。
	var workers sync.WaitGroup
	for range min(4, len(work)) {
		workers.Go(func() {
			for entry := range queue {
				results[entry.index].ActionResult = m.recoverReserved(entry.item, entry.record)
			}
		})
	}
	workers.Wait()
	return BatchControlResult{Items: results}
}
