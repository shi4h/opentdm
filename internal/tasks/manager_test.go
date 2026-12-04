package tasks

import (
	"bytes"
	"context"
	"crypto/sha256"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"
)

// openTestManager 为每个场景创建独立目录，测试不读写实际应用及旧 TDM 数据。
func openTestManager(t *testing.T) (*Manager, string, string) {
	t.Helper()
	root := t.TempDir()
	data := filepath.Join(root, "data")
	downloads := filepath.Join(root, "downloads")
	m, err := New(data, downloads)
	if err != nil {
		t.Fatal(err)
	}
	return m, data, downloads
}

// stopManager 通过正式退出入口停止网络并保存，随后释放锁；不以强杀线程代替生命周期测试。
func stopManager(t *testing.T, m *Manager) {
	t.Helper()
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	if err := m.Shutdown(ctx); err != nil {
		t.Fatal(err)
	}
	if err := m.Close(); err != nil {
		t.Fatal(err)
	}
}

// waitTasks 以公开快照等待可观察结果，超时报告实际状态而不是只检查管理器内部字段。
func waitTasks(t *testing.T, m *Manager, condition func([]TaskView) bool) []TaskView {
	t.Helper()
	deadline := time.Now().Add(10 * time.Second)
	for time.Now().Before(deadline) {
		view := m.Snapshot().Tasks
		if condition(view) {
			return view
		}
		time.Sleep(10 * time.Millisecond)
	}
	t.Fatalf("等待任务状态超时：%+v", m.Snapshot())
	return nil
}

// rangeHandler 提供真实 Range 测试源；可选闸门控制正文，元数据探测始终可完成。
func rangeHandler(payload []byte, gate <-chan struct{}, requested func(string)) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		var start, end int64
		if r.Method != http.MethodGet {
			w.WriteHeader(405)
			return
		}
		if _, err := fmt.Sscanf(r.Header.Get("Range"), "bytes=%d-%d", &start, &end); err != nil {
			w.WriteHeader(400)
			return
		}
		if start < 0 || end >= int64(len(payload)) || start > end {
			w.WriteHeader(416)
			return
		}
		w.Header().Set("Content-Range", fmt.Sprintf("bytes %d-%d/%d", start, end, len(payload)))
		// 此夹具验证可安全续传的多块文件，必须提供版本标识；无标识场景另有专项覆盖。
		w.Header().Set("ETag", `"range-fixture-v1"`)
		w.Header().Set("Content-Length", fmt.Sprint(end-start+1))
		w.WriteHeader(206)
		// 探测和实际数据请求分开计数，调度测试不能把探测误当第四个活动任务。
		if end > 0 {
			if requested != nil {
				requested(r.URL.Path)
			}
			if gate != nil {
				select {
				case <-gate:
				case <-r.Context().Done():
					return
				}
			}
		}
		_, _ = w.Write(payload[start : end+1])
	})
}

// TestAddIdempotencyAndReload 验证并发重复提交只产生一个真实任务，完整文件可校验且重启仍可见。
func TestAddIdempotencyAndReload(t *testing.T) {
	payload := bytes.Repeat([]byte("真实下载测试"), 32769)
	server := httptest.NewServer(rangeHandler(payload, nil, nil))
	defer server.Close()
	m, data, directory := openTestManager(t)
	request := AddRequest{Submission: "same-submission", URL: server.URL + "/file.bin", Directory: directory}
	results := make(chan AddResult, 20)
	var callers sync.WaitGroup
	for range 20 {
		callers.Go(func() { results <- m.Add(request) })
	}
	callers.Wait()
	close(results)
	id := ""
	for result := range results {
		if result.Error != "" {
			t.Fatal(result)
		}
		if id != "" && id != result.ID {
			t.Fatal("重复创建任务")
		}
		id = result.ID
	}
	views := waitTasks(t, m, func(items []TaskView) bool { return len(items) == 1 && items[0].State == "completed" })
	actual, err := os.ReadFile(filepath.Join(directory, "file.bin"))
	if err != nil {
		t.Fatal(err)
	}
	if len(actual) != len(payload) || sha256.Sum256(actual) != sha256.Sum256(payload) || views[0].Downloaded != int64(len(payload)) {
		t.Fatal("真实文件或可见进度不完整")
	}
	stopManager(t, m)
	// 关闭测试源后重启仍能显示完成任务；同一已接收提交不需要再次访问网络。
	server.Close()
	reloaded, err := New(data, directory)
	if err != nil {
		t.Fatal(err)
	}
	defer stopManager(t, reloaded)
	if result := reloaded.Add(request); result.ID != id || len(reloaded.Snapshot().Tasks) != 1 {
		t.Fatalf("重启幂等失败：%+v", result)
	}
}

// TestThreeTaskSlotsAndShutdown 用阻塞正文确认最多三任务开始，剩余排队；释放后所有任务得到完整文件。
func TestThreeTaskSlotsAndShutdown(t *testing.T) {
	payload := bytes.Repeat([]byte("slot-test"), 8192)
	gate := make(chan struct{})
	var mu sync.Mutex
	seen := make(map[string]bool)
	server := httptest.NewServer(rangeHandler(payload, gate, func(path string) { mu.Lock(); seen[path] = true; mu.Unlock() }))
	defer server.Close()
	m, _, directory := openTestManager(t)
	defer stopManager(t, m)
	for index := range 5 {
		result := m.Add(AddRequest{Submission: fmt.Sprintf("submit-%02d", index), URL: fmt.Sprintf("%s/file-%d.bin", server.URL, index), Directory: directory})
		if result.Error != "" {
			t.Fatal(result)
		}
	}
	view := m.Snapshot().Tasks
	active, queued := 0, 0
	for _, item := range view {
		if item.State == "downloading" {
			active++
		}
		if item.State == "queued" {
			queued++
		}
	}
	if active != 3 || queued != 2 {
		t.Fatalf("调度数量错误 %d/%d", active, queued)
	}
	// 给已派发连接时间抵达服务器，确认其身份没有包含排队任务。
	deadline := time.Now().Add(3 * time.Second)
	for {
		mu.Lock()
		count := len(seen)
		mu.Unlock()
		if count == 3 {
			break
		}
		if time.Now().After(deadline) {
			t.Fatal("活动任务未发起真实请求")
		}
		time.Sleep(10 * time.Millisecond)
	}
	mu.Lock()
	if seen["/file-3.bin"] || seen["/file-4.bin"] {
		t.Error("排队任务提前传输")
	}
	mu.Unlock()
	close(gate)
	waitTasks(t, m, func(items []TaskView) bool {
		for _, item := range items {
			if item.State != "completed" {
				return false
			}
		}
		return len(items) == 5
	})
	for index := range 5 {
		actual, err := os.ReadFile(filepath.Join(directory, fmt.Sprintf("file-%d.bin", index)))
		if err != nil || !bytes.Equal(actual, payload) {
			t.Fatalf("文件 %d 错误：%v", index, err)
		}
	}
}

// TestShutdownPersistsPaused 验证等待中的网络请求可取消，重启不自动传输，未完整数据没有最终文件。
func TestShutdownPersistsPaused(t *testing.T) {
	gate := make(chan struct{})
	var requests atomic.Int32
	server := httptest.NewServer(rangeHandler(bytes.Repeat([]byte("x"), 65536), gate, func(string) { requests.Add(1) }))
	defer server.Close()
	m, data, directory := openTestManager(t)
	for index := range 4 {
		if result := m.Add(AddRequest{Submission: fmt.Sprintf("pause-%02d", index), URL: fmt.Sprintf("%s/paused-%d.bin", server.URL, index), Directory: directory}); result.Error != "" {
			t.Fatal(result)
		}
	}
	stopManager(t, m)
	before := requests.Load()
	reloaded, err := New(data, directory)
	if err != nil {
		t.Fatal(err)
	}
	defer stopManager(t, reloaded)
	for _, item := range reloaded.Snapshot().Tasks {
		if item.State != "paused" {
			t.Fatalf("重启状态错误：%s", item.State)
		}
		if _, err := os.Stat(filepath.Join(directory, item.Filename)); !os.IsNotExist(err) {
			t.Fatal("取消生成了最终文件")
		}
	}
	time.Sleep(80 * time.Millisecond)
	if requests.Load() != before {
		t.Fatal("重启发生了自动传输")
	}
}

// TestInvalidInputAndConflicts 验证输入错误不会创建任务，目标冲突保留原文件并提供可修改的字段。
func TestInvalidInputAndConflicts(t *testing.T) {
	m, _, directory := openTestManager(t)
	defer stopManager(t, m)
	server := httptest.NewServer(rangeHandler([]byte("payload"), nil, nil))
	defer server.Close()
	cases := []struct {
		request AddRequest
		field   string
	}{
		{AddRequest{Submission: "bad-url-01", URL: "ftp://example.org/file", Directory: directory}, "url"},
		{AddRequest{Submission: "bad-dir-01", URL: server.URL, Directory: filepath.Join(directory, "missing")}, "directory"},
		{AddRequest{Submission: "bad-name-01", URL: server.URL, Directory: directory, Filename: "../escape"}, "filename"},
		{AddRequest{Submission: "bad-name-02", URL: server.URL, Directory: directory, Filename: "CON.txt"}, "filename"},
	}
	for _, item := range cases {
		result := m.Add(item.request)
		if result.Field != item.field || result.ID != "" {
			t.Fatalf("校验错误：%+v", result)
		}
	}
	if err := os.WriteFile(filepath.Join(directory, "existing.bin"), []byte("原文件"), 0o600); err != nil {
		t.Fatal(err)
	}
	result := m.Add(AddRequest{Submission: "conflict-01", URL: server.URL, Directory: directory, Filename: "existing.bin"})
	if result.Field != "filename" || len(m.Snapshot().Tasks) != 0 {
		t.Fatalf("冲突未被拒绝：%+v", result)
	}
	actual, _ := os.ReadFile(filepath.Join(directory, "existing.bin"))
	if string(actual) != "原文件" {
		t.Fatal("原文件被覆盖")
	}
}

// TestStoreSaveFailure 在任务库目标被占为目录时验证提交失败，既不传输也不留下待调度任务。
func TestStoreSaveFailure(t *testing.T) {
	m, data, directory := openTestManager(t)
	var actualRequests atomic.Int32
	server := httptest.NewServer(rangeHandler([]byte("payload"), nil, func(string) { actualRequests.Add(1) }))
	defer server.Close()
	conflict := filepath.Join(data, "tasks.json")
	if err := os.Mkdir(conflict, 0o700); err != nil {
		t.Fatal(err)
	}
	result := m.Add(AddRequest{Submission: "save-failure", URL: server.URL, Directory: directory, Filename: "file.bin"})
	if result.Error == "" || len(m.Snapshot().Tasks) != 0 || actualRequests.Load() != 0 {
		t.Fatalf("保存失败仍入队：%+v", result)
	}
	// 只移除本测试创建的空目录以恢复保存能力，再通过正式路径退出。
	if err := os.Remove(conflict); err != nil {
		t.Fatal(err)
	}
	stopManager(t, m)
}

// TestInstanceLockProcess 用第二个进程打开同一目录，证明锁不是仅在当前管理器对象内生效。
func TestInstanceLockProcess(t *testing.T) {
	if directory := os.Getenv("OPENTDM_LOCK_TEST"); directory != "" {
		m, err := New(directory, filepath.Join(directory, "downloads"))
		if err == nil {
			stopManager(t, m)
			t.Fatal("第二进程获得了锁")
		}
		if !strings.Contains(err.Error(), "独占") {
			t.Fatalf("预期独占锁错误：%v", err)
		}
		return
	}
	m, data, _ := openTestManager(t)
	defer stopManager(t, m)
	command := exec.Command(os.Args[0], "-test.run=^TestInstanceLockProcess$", "-test.v")
	command.Env = append(os.Environ(), "OPENTDM_LOCK_TEST="+data)
	output, err := command.CombinedOutput()
	if err != nil {
		t.Fatalf("跨进程互斥失败：%v\n%s", err, output)
	}
}
