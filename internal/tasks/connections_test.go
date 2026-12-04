package tasks

import (
	"bytes"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"opentdm/internal/hftest"
	"opentdm/internal/huggingface"
	"opentdm/internal/requestlimit"
	"opentdm/internal/transfer"
)

// TestConnectionsChangeAppliesOnResume 设置生效边界为下一次调度，当前请求不改变；重启后仍按原偏移续传。
func TestConnectionsChangeAppliesOnResume(t *testing.T) {
	source, server := newResumeSource(t, true)
	manager, data, directory := openTestManager(t)
	two := 2
	request := AddRequest{Submission: "connections-submit", URL: server.URL + "/file.bin", Directory: directory, Connections: &two}
	result := manager.Add(request)
	if result.Error != "" {
		stopManager(t, manager)
		t.Fatal(result)
	}
	waitTasks(t, manager, func(items []TaskView) bool { return items[0].Downloaded >= 2048 })
	if action := manager.SetConnections(ConnectionsRequest{ID: result.ID, Connections: 16}); action.Error != "" || !strings.Contains(action.Notice, "当前下载不变") {
		stopManager(t, manager)
		t.Fatal(action)
	}
	view := manager.Details(result.ID)
	if view.Connections != 16 || view.RunningConnections != 2 {
		stopManager(t, manager)
		t.Fatal("保存偏好错误改变了本轮配置")
	}
	source.mu.Lock()
	before := len(source.requests)
	source.mu.Unlock()
	if before != 2 {
		stopManager(t, manager)
		t.Fatalf("本轮提前改变并发：%d", before)
	}
	if action := manager.Pause(result.ID); action.Error != "" {
		stopManager(t, manager)
		t.Fatal(action)
	}
	chunks := manager.tasks[0].progress.Snapshot()
	stopManager(t, manager)
	reloaded, err := New(data, directory)
	if err != nil {
		t.Fatal(err)
	}
	defer stopManager(t, reloaded)
	if reloaded.Snapshot().Tasks[0].Connections != 16 {
		t.Fatal("配置未持久化")
	}
	start := source.release()
	if action := reloaded.Resume(result.ID); action.Error != "" {
		t.Fatal(action)
	}
	checkCompleted(t, reloaded, directory, source.payload)
	source.mu.Lock()
	requests := append([]resumeRequest(nil), source.requests[start:]...)
	source.mu.Unlock()
	for _, chunk := range chunks {
		found := false
		for _, actual := range requests {
			if actual.start == chunk.Start+chunk.Downloaded && actual.end == chunk.End {
				found = true
			}
		}
		if !found {
			t.Fatal("调整配置后重切分块或丢失断点")
		}
	}
}

// TestConnectionsLegacyAndFailure 缺省旧记录加载为八路，非法新增被拒绝，设置保存失败仍使用原配置。
func TestConnectionsLegacyAndFailure(t *testing.T) {
	manager, data, directory := openTestManager(t)
	for _, invalid := range []int{0, -1, 33} {
		result := manager.Add(AddRequest{Submission: "invalid-config", URL: "http://unused.invalid/file.bin", Directory: directory, Connections: &invalid})
		if result.Field != "connections" {
			stopManager(t, manager)
			t.Fatal("非法新增未在探测前拒绝")
		}
	}
	_, server := newResumeSource(t, true)
	id := addPartial(t, manager, server.URL, directory)
	if result := manager.Pause(id); result.Error != "" {
		stopManager(t, manager)
		t.Fatal(result)
	}
	manager.mu.Lock()
	original := manager.store.directory
	manager.store.directory = filepath.Join(original, "missing")
	manager.mu.Unlock()
	action := manager.SetConnections(ConnectionsRequest{ID: id, Connections: 32})
	manager.mu.Lock()
	manager.store.directory = original
	manager.mu.Unlock()
	if action.Error == "" || manager.Snapshot().Tasks[0].Connections != 8 {
		stopManager(t, manager)
		t.Fatal("设置保存失败没有回退")
	}
	stopManager(t, manager)
	// 构造真正缺字段的旧 JSON，而不是靠 Go 的零值模拟迁移结果。
	filename := filepath.Join(data, "tasks.json")
	raw, err := os.ReadFile(filename)
	if err != nil {
		t.Fatal(err)
	}
	var db map[string]any
	if err := json.Unmarshal(raw, &db); err != nil {
		t.Fatal(err)
	}
	delete(db["records"].([]any)[0].(map[string]any), "connections")
	raw, err = json.Marshal(db)
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filename, raw, 0600); err != nil {
		t.Fatal(err)
	}
	reloaded, err := New(data, directory)
	if err != nil {
		t.Fatal(err)
	}
	defer stopManager(t, reloaded)
	if reloaded.Snapshot().Tasks[0].Connections != 8 || reloaded.Snapshot().Tasks[0].ID != id {
		t.Fatal("旧任务没有保持默认与身份")
	}
	if result := reloaded.Add(AddRequest{Submission: "resume-submission", URL: server.URL + "/file.bin", Directory: directory}); result.ID != id {
		t.Fatal("默认设置破坏了旧提交幂等性")
	}
}

// TestHFResourceWaitAndPause HF 解析、跳转和正文在同一限额下运行，暂停可以取消真实额度等待并清零计数。
func TestHFResourceWaitAndPause(t *testing.T) {
	f := hftest.New(t, false)
	f.HoldBody.Store(true)
	manager, _, directory := openTestManager(t)
	defer stopManager(t, manager)
	manager.engine.Close()
	manager.hf.Close()
	client := f.Client()
	client.Transport = requestlimit.New(requestlimit.Config{Global: 3, PerHost: 2, ControlReserve: 1}).Wrap(client.Transport)
	manager.engine = transfer.NewWithClient(client)
	manager.hf = huggingface.New(manager.vault.Read, client)
	result := manager.Add(AddRequest{Submission: "quota-hf-task", URL: hftest.Link, Directory: directory})
	if result.Error != "" {
		t.Fatal(result)
	}
	waitTasks(t, manager, func(items []TaskView) bool { return items[0].WaitingResources > 0 && items[0].Downloaded > 0 })
	view := manager.Details(result.ID)
	if view.ActiveTransfers > 2 || view.WaitingResources == 0 {
		t.Fatal("资源等待被误报成全部传输")
	}
	if action := manager.Pause(result.ID); action.Error != "" {
		t.Fatal(action)
	}
	view = manager.Details(result.ID)
	if view.WaitingResources != 0 || view.ActiveTransfers != 0 || view.RunningConnections != 0 {
		t.Fatal("暂停后仍有工作或等待残留")
	}
}

// TestThreeConfiguredTasksMakeProgress 首任务三十二路占满正文份额后，其他任务仍可探测入队并按释放顺序推进。
func TestThreeConfiguredTasksMakeProgress(t *testing.T) {
	payload := bytes.Repeat([]byte("three-task-contents"), 4096)
	gates := map[string]chan struct{}{"/a.bin": make(chan struct{}), "/b.bin": make(chan struct{}), "/c.bin": make(chan struct{})}
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		var start, end int
		fmt.Sscanf(r.Header.Get("Range"), "bytes=%d-%d", &start, &end)
		w.Header().Set("Content-Length", fmt.Sprint(end-start+1))
		w.Header().Set("Content-Range", fmt.Sprintf("bytes %d-%d/%d", start, end, len(payload)))
		w.Header().Set("ETag", `"three-task-v1"`)
		w.WriteHeader(206)
		if start == 0 && end == 0 {
			_, _ = w.Write(payload[:1])
			return
		}
		first := min(end+1, start+32)
		_, _ = w.Write(payload[start:first])
		w.(http.Flusher).Flush()
		select {
		case <-gates[r.URL.Path]:
		case <-r.Context().Done():
			return
		}
		_, _ = w.Write(payload[first : end+1])
	}))
	defer server.Close()
	manager, _, directory := openTestManager(t)
	defer stopManager(t, manager)
	connections := 32
	for _, name := range []string{"a", "b", "c"} {
		result := manager.Add(AddRequest{Submission: "three-task-" + name, URL: server.URL + "/" + name + ".bin", Directory: directory, Connections: &connections})
		if result.Error != "" {
			t.Fatal(result)
		}
		if name == "a" {
			waitTasks(t, manager, func(items []TaskView) bool { return items[0].Downloaded >= 32*32 })
		}
	}
	waitTasks(t, manager, func(items []TaskView) bool {
		return len(items) == 3 && items[1].WaitingResources > 0 && items[2].WaitingResources > 0
	})
	for index, name := range []string{"a", "b", "c"} {
		close(gates["/"+name+".bin"])
		waitTasks(t, manager, func(items []TaskView) bool { return items[index].State == "completed" })
		if index < 2 {
			waitTasks(t, manager, func(items []TaskView) bool { return items[index+1].Downloaded > 0 })
		}
		actual, err := os.ReadFile(filepath.Join(directory, name+".bin"))
		if err != nil || !bytes.Equal(actual, payload) {
			t.Fatal("并发竞争后的文件内容错误")
		}
	}
}
