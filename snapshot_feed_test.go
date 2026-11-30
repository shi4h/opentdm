package main

import (
	"context"
	"sync"
	"testing"
	"time"

	"opentdm/internal/tasks"
)

type feedSource struct {
	busy  bool
	reads int
	state string
}

// Busy 模拟引擎的活动事实，测试关注从活动到终态的边界，而不是下载实现细节。
func (s *feedSource) Busy() bool { return s.busy }

// Snapshot 记录实际快照次数，验证空闲循环没有隐藏的持续分配。
func (s *feedSource) Snapshot() tasks.Snapshot {
	s.reads++
	return tasks.Snapshot{Tasks: []tasks.TaskView{{ID: "a", State: s.state}}}
}

// TestSnapshotFeedTerminal 检查暂停、失败和完成都会多发一次最终事实，此后空闲不再生成数据。
func TestSnapshotFeedTerminal(t *testing.T) {
	for _, terminal := range []string{"paused", "failed", "completed"} {
		t.Run(terminal, func(t *testing.T) {
			source := &feedSource{}
			var received []listSnapshot
			feed := &snapshotFeed{source: source, publish: func(view listSnapshot) { received = append(received, view) }}
			now := time.Now()
			feed.tick(now)
			if source.reads != 0 {
				t.Fatal("空闲时不应生成快照")
			}
			// 引擎活动开启推送；期间手动读取与定时推送共用递增版本。
			source.busy, source.state = true, "downloading"
			feed.tick(now.Add(time.Second))
			manual := feed.read()
			source.busy, source.state = false, terminal
			feed.tick(now.Add(2 * time.Second))
			feed.tick(now.Add(3 * time.Second))
			if len(received) != 2 || received[1].View.Tasks[0].State != terminal {
				t.Fatalf("终态没有恰好发布一次：%+v", received)
			}
			if received[0].Revision >= manual.Revision || manual.Revision >= received[1].Revision || source.reads != 3 {
				t.Fatal("版本乱序或空闲仍在生成快照")
			}
		})
	}
}

// TestSnapshotFeedVisibility 检查隐藏页面降到两秒，恢复可见后下一拍恢复；不以少刷可见页伪造低占用。
func TestSnapshotFeedVisibility(t *testing.T) {
	source := &feedSource{busy: true}
	feed := &snapshotFeed{source: source, publish: func(listSnapshot) {}}
	now := time.Now()
	feed.tick(now)
	feed.setHidden(true)
	for i := 1; i < 4; i++ {
		feed.tick(now.Add(time.Duration(i) * 500 * time.Millisecond))
	}
	if source.reads != 1 {
		t.Fatal("隐藏页面没有降频")
	}
	feed.tick(now.Add(2 * time.Second))
	feed.setHidden(false)
	feed.tick(now.Add(2500 * time.Millisecond))
	if source.reads != 3 {
		t.Fatal("恢复可见后没有恢复推送")
	}
}

// TestSnapshotFeedCancel 验证关闭信号与已就绪 tick 同时存在时也不会产生退出后的发布。
func TestSnapshotFeedCancel(t *testing.T) {
	source := &feedSource{busy: true}
	feed := &snapshotFeed{source: source, publish: func(listSnapshot) { t.Fatal("关闭后仍发布") }}
	ctx, cancel := context.WithCancel(context.Background())
	ticks := make(chan time.Time, 1)
	ticks <- time.Now()
	cancel()
	feed.run(ctx, ticks)
	if source.reads != 0 {
		t.Fatal("关闭后仍读取任务")
	}
}

// TestSnapshotFeedConcurrent 重现手动读取、后台发布和隐藏通知并发，所有生成版本必须唯一且连续。
func TestSnapshotFeedConcurrent(t *testing.T) {
	source := &feedSource{busy: true, state: "downloading"}
	revisions := make(chan uint64, 512)
	feed := &snapshotFeed{source: source, publish: func(view listSnapshot) { revisions <- view.Revision }}
	var workers sync.WaitGroup
	// 手动读取可以先返回后投递，因此不能按通道到达顺序断言版本；检查完整集合覆盖所有生成值。
	workers.Go(func() {
		for i := 0; i < 100; i++ {
			revisions <- feed.read().Revision
		}
	})
	workers.Go(func() {
		now := time.Now()
		for i := 0; i < 100; i++ {
			feed.tick(now.Add(time.Duration(i) * time.Second))
		}
	})
	// 可见性改变只调整周期，不能重置发布序号或另建一条发布链。
	workers.Go(func() {
		for i := 0; i < 100; i++ {
			feed.setHidden(i%2 == 0)
		}
	})
	workers.Wait()
	close(revisions)
	seen := make(map[uint64]bool)
	for revision := range revisions {
		if seen[revision] {
			t.Fatalf("并发产生重复版本 %d", revision)
		}
		seen[revision] = true
	}
	// 每个快照都被唯一归档，既不能跳过生成值，也不能遗漏一次实际读取。
	if len(seen) != source.reads {
		t.Fatal("快照计数与收到的版本不一致")
	}
	for revision := uint64(1); revision <= uint64(source.reads); revision++ {
		if !seen[revision] {
			t.Fatalf("缺少版本 %d", revision)
		}
	}
}
