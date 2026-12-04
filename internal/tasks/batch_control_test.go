package tasks

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"sync"
	"sync/atomic"
	"testing"
	"time"
)

// addControlTasks 通过正式新增入口创建受控任务，不以伪造内部活动计数替代调度边界。
func addControlTasks(t *testing.T, m *Manager, source, directory string, count int) []string {
	t.Helper()
	var ids []string
	for index := range count {
		result := m.Add(AddRequest{Submission: fmt.Sprintf("control-%d", index), URL: fmt.Sprintf("%s/file-%d.bin", source, index), Directory: directory})
		if result.Error != "" {
			t.Fatal(result)
		}
		ids = append(ids, result.ID)
	}
	return ids
}

// requireControlSuccess 检查逐项身份与结果，不能只凭整批 error 为空宣称所有任务成功。
func requireControlSuccess(t *testing.T, result BatchControlResult, ids []string) {
	t.Helper()
	if result.Error != "" || len(result.Items) != len(ids) {
		t.Fatal(result)
	}
	for index, item := range result.Items {
		if item.ID != ids[index] || item.Error != "" {
			t.Fatal(result)
		}
	}
}

// TestBatchPauseReservesQueueAndPersists 用真实三任务槽位复现逐项循环暂停的队列抢跑，目标顺序故意先活动后排队。
func TestBatchPauseReservesQueueAndPersists(t *testing.T) {
	gate := make(chan struct{})
	var guard sync.Mutex
	seen := make(map[string]bool)
	server := httptest.NewServer(rangeHandler(bytes.Repeat([]byte("pause-batch"), 4096), gate, func(path string) { guard.Lock(); seen[path] = true; guard.Unlock() }))
	defer server.Close()
	m, data, directory := openTestManager(t)
	defer stopManager(t, m)
	ids := addControlTasks(t, m, server.URL, directory, 6)
	targets := []string{ids[0], ids[3], ids[4]}
	result := m.ControlBatch(BatchControlRequest{Action: "Pause", IDs: targets})
	requireControlSuccess(t, result, targets)
	// 未选中的第六项可以补位，第三、四个排队目标必须保持从未发起正文。
	waitTasks(t, m, func(tasks []TaskView) bool { return tasks[5].State == "downloading" })
	guard.Lock()
	escaped := seen["/file-3.bin"] || seen["/file-4.bin"]
	guard.Unlock()
	if escaped {
		t.Fatal("批量暂停期间所选排队任务抢跑")
	}
	content, err := os.ReadFile(filepath.Join(data, "tasks.json"))
	if err != nil {
		t.Fatal(err)
	}
	var saved struct {
		Records []Record `json:"records"`
	}
	if err := json.Unmarshal(content, &saved); err != nil {
		t.Fatal(err)
	}
	for _, index := range []int{0, 3, 4} {
		if saved.Records[index].State != "paused" {
			t.Fatal("成功回执早于持久化")
		}
	}
	// 完成项和已暂停项不适用；失败回执也保留输入目标，不悄悄丢弃混合状态。
	close(gate)
	waitTasks(t, m, func(tasks []TaskView) bool { return tasks[1].State == "completed" })
	mixed := m.ControlBatch(BatchControlRequest{Action: "Pause", IDs: []string{ids[0], ids[1]}})
	if len(mixed.Items) != 2 || mixed.Items[0].Error == "" || mixed.Items[1].Error == "" {
		t.Fatal(mixed)
	}
}

// TestBatchRecoveryBoundedAndCompeting 单批及两个单项恢复共用四路准备，重复批次不能再次派发已保留身份。
func TestBatchRecoveryBoundedAndCompeting(t *testing.T) {
	bodyGate, probeGate := make(chan struct{}), make(chan struct{})
	var recovering atomic.Bool
	var active, peak, probes atomic.Int32
	entered := make(chan struct{})
	payload := bytes.Repeat([]byte("recovery-content"), 4096)
	base := rangeHandler(payload, bodyGate, nil)
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if recovering.Load() && r.Header.Get("Range") == "bytes=0-0" {
			current := active.Add(1)
			defer active.Add(-1)
			for old := peak.Load(); current > old && !peak.CompareAndSwap(old, current); old = peak.Load() {
			}
			if probes.Add(1) == 4 {
				close(entered)
			}
			select {
			case <-probeGate:
			case <-r.Context().Done():
				return
			}
		}
		base.ServeHTTP(w, r)
	}))
	defer server.Close()
	m, _, directory := openTestManager(t)
	defer stopManager(t, m)
	ids := addControlTasks(t, m, server.URL, directory, 12)
	requireControlSuccess(t, m.ControlBatch(BatchControlRequest{Action: "Pause", IDs: ids}), ids)
	recovering.Store(true)
	done := make(chan BatchControlResult, 1)
	go func() { done <- m.ControlBatch(BatchControlRequest{Action: "Resume", IDs: ids[:10]}) }()
	select {
	case <-entered:
	case <-time.After(3 * time.Second):
		t.Fatal("四路恢复未进入来源")
	}
	// 其余六项虽未得到名额，也已经占有 checking 身份，单项操作不能越过批次预约。
	if result := m.Resume(ids[8]); result.Error == "" {
		t.Fatal("重复单项恢复被接收")
	}
	duplicate := m.ControlBatch(BatchControlRequest{Action: "Resume", IDs: ids[:10]})
	for _, result := range duplicate.Items {
		if result.Error == "" {
			t.Fatal("重复批次恢复被接收")
		}
	}
	singles := make(chan ActionResult, 2)
	for _, id := range ids[10:] {
		go func() { singles <- m.Resume(id) }()
	}
	close(probeGate)
	close(bodyGate)
	requireControlSuccess(t, <-done, ids[:10])
	for range 2 {
		if result := <-singles; result.Error != "" {
			t.Fatal(result)
		}
	}
	waitTasks(t, m, func(tasks []TaskView) bool {
		for _, task := range tasks {
			if task.State != "completed" {
				return false
			}
		}
		return true
	})
	if peak.Load() != 4 || probes.Load() != 12 {
		t.Fatalf("峰值 %d，探测 %d", peak.Load(), probes.Load())
	}
	for index := range 12 {
		actual, err := os.ReadFile(filepath.Join(directory, fmt.Sprintf("file-%d.bin", index)))
		if err != nil || !bytes.Equal(actual, payload) {
			t.Fatal("批量恢复最终内容不一致")
		}
	}
}

// TestBatchRetryMixedAndProbeFailure 通过真实正文拒绝制造失败记录，校验成功与源拒绝分别反馈且不新增任务。
func TestBatchRetryMixedAndProbeFailure(t *testing.T) {
	var allow atomic.Bool
	base := rangeHandler(bytes.Repeat([]byte("retry-content"), 2048), nil, nil)
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		probe := r.Header.Get("Range") == "bytes=0-0"
		if !allow.Load() && !probe || allow.Load() && r.URL.Path == "/file-1.bin" {
			w.WriteHeader(403)
			return
		}
		base.ServeHTTP(w, r)
	}))
	defer server.Close()
	m, _, directory := openTestManager(t)
	defer stopManager(t, m)
	ids := addControlTasks(t, m, server.URL, directory, 2)
	waitTasks(t, m, func(tasks []TaskView) bool { return tasks[0].State == "failed" && tasks[1].State == "failed" })
	allow.Store(true)
	result := m.ControlBatch(BatchControlRequest{Action: "Retry", IDs: ids})
	if result.Error != "" || len(result.Items) != 2 || result.Items[0].Error != "" || result.Items[1].Error == "" {
		t.Fatal(result)
	}
	waitTasks(t, m, func(tasks []TaskView) bool {
		return len(tasks) == 2 && tasks[0].State == "completed" && tasks[1].State == "failed" && tasks[1].Operation == ""
	})
}

// TestBatchRecoveryShutdownAndEnvelope 保存退出取消四路来源和剩余预约，损坏信封在修改任何任务前拒绝。
func TestBatchRecoveryShutdownAndEnvelope(t *testing.T) {
	var recovering atomic.Bool
	var probes atomic.Int32
	bodyGate := make(chan struct{})
	entered := make(chan struct{})
	base := rangeHandler(bytes.Repeat([]byte("shutdown-control"), 2048), bodyGate, nil)
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if recovering.Load() && r.Header.Get("Range") == "bytes=0-0" {
			if probes.Add(1) == 4 {
				close(entered)
			}
			<-r.Context().Done()
			return
		}
		base.ServeHTTP(w, r)
	}))
	defer server.Close()
	m, data, directory := openTestManager(t)
	defer stopManager(t, m)
	ids := addControlTasks(t, m, server.URL, directory, 16)
	for _, request := range []BatchControlRequest{{Action: "Delete", IDs: ids}, {Action: "Pause", IDs: []string{ids[0], ids[0]}}, {Action: "Pause", IDs: []string{"invalid"}}} {
		if result := m.ControlBatch(request); result.Error == "" {
			t.Fatal("非法信封未拒绝")
		}
	}
	requireControlSuccess(t, m.ControlBatch(BatchControlRequest{Action: "Pause", IDs: ids}), ids)
	// 排队暂停保存失败回滚内存状态；沿用原任务库，不伪报成功。
	m.mu.Lock()
	m.tasks[15].record.State = "queued"
	original := m.store.directory
	m.store.directory = filepath.Join(data, "missing")
	m.mu.Unlock()
	failed := m.ControlBatch(BatchControlRequest{Action: "Pause", IDs: ids[15:]})
	m.mu.Lock()
	m.store.directory = original
	state := m.tasks[15].record.State
	m.tasks[15].record.State = "paused"
	m.mu.Unlock()
	if len(failed.Items) != 1 || failed.Items[0].Error == "" || state != "queued" {
		t.Fatal("保存失败伪报暂停")
	}
	recovering.Store(true)
	done := make(chan BatchControlResult, 4)
	// 四个不同批次同时等待，共享额度仍只有四个；第五批不额外制造工作。
	for index := range 4 {
		go func() { done <- m.ControlBatch(BatchControlRequest{Action: "Resume", IDs: ids[index*4 : (index+1)*4]}) }()
	}
	select {
	case <-entered:
	case <-time.After(3 * time.Second):
		t.Fatal("恢复未开始")
	}
	waitTasks(t, m, func(tasks []TaskView) bool {
		for _, task := range tasks {
			if task.Operation != "checking" {
				return false
			}
		}
		return true
	})
	if result := m.ControlBatch(BatchControlRequest{Action: "Resume", IDs: ids[:1]}); result.Error == "" {
		t.Fatal("第五个在途控制批次未被拒绝")
	}
	ctx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
	defer cancel()
	if err := m.Shutdown(ctx); err != nil {
		t.Fatal(err)
	}
	for range 4 {
		result := <-done
		if len(result.Items) != 4 {
			t.Fatal(result)
		}
		for _, item := range result.Items {
			if item.Error == "" {
				t.Fatal("退出取消被误报恢复成功")
			}
		}
	}
	if probes.Load() > 4 || m.Busy() {
		t.Fatal("退出遗留批量工作")
	}
	for _, task := range m.Snapshot().Tasks {
		if task.Operation != "" || task.State != "paused" {
			t.Fatal(task)
		}
	}
}
