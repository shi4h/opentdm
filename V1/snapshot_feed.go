package main

import (
	"context"
	"sync"
	"time"

	"opentdm/internal/tasks"
)

type listSnapshot struct {
	Revision uint64         `json:"revision"`
	View     tasks.Snapshot `json:"view"`
}

type snapshotSource interface {
	Snapshot() tasks.Snapshot
	Busy() bool
}

// snapshotFeed 只保留当前序号与活动状态，不缓存历史快照；一个主窗口共用一个发布循环。
type snapshotFeed struct {
	mu       sync.Mutex
	source   snapshotSource
	publish  func(listSnapshot)
	revision uint64
	wasBusy  bool
	hidden   bool
	lastSent time.Time
}

// read 将序号和快照放在同一临界区生成，防止用户操作回执与定时消息乱序时回退进度。
func (f *snapshotFeed) read() listSnapshot {
	f.mu.Lock()
	defer f.mu.Unlock()
	return f.readLocked()
}

// readLocked 仅在持有发布锁时调用；管理器仍是任务状态的唯一来源，不复制业务状态机。
func (f *snapshotFeed) readLocked() listSnapshot {
	f.revision++
	return listSnapshot{Revision: f.revision, View: f.source.Snapshot()}
}

// setHidden 根据页面可见性降频；重新显示允许下一拍立即补上最新状态。
func (f *snapshotFeed) setHidden(hidden bool) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.hidden = hidden
	if !hidden {
		f.lastSent = time.Time{}
	}
}

// tick 活动时最多每半秒发布，隐藏时最多每两秒；结束后的最后一拍也必须发送完成或失败事实。
func (f *snapshotFeed) tick(now time.Time) {
	f.mu.Lock()
	defer f.mu.Unlock()
	interval := 500 * time.Millisecond
	if f.hidden {
		interval = 2 * time.Second
	}
	if now.Sub(f.lastSent) < interval {
		return
	}
	// 原主窗口长期反复绑定读取导致渲染器增长；空闲时也不生成快照或投递无效事件。
	busy := f.source.Busy()
	if !busy && !f.wasBusy {
		return
	}
	f.wasBusy = busy
	f.lastSent = now
	f.publish(f.readLocked())
}

// run 由应用生命周期持有；取消后等待循环退出，再释放管理器，避免关闭后的投递和残留协程。
func (f *snapshotFeed) run(ctx context.Context, ticks <-chan time.Time) {
	for {
		select {
		case <-ctx.Done():
			return
		case now, ok := <-ticks:
			if !ok || ctx.Err() != nil {
				return
			}
			f.tick(now)
		}
	}
}
