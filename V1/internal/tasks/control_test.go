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
	"testing"
	"time"
)

type resumeRequest struct{ start, end int64 }
type resumeSource struct {
	mu        sync.Mutex
	payload   []byte
	requests  []resumeRequest
	released  bool
	ranges    bool
	validator string
	probeGate <-chan struct{}
}

// newResumeSource 每个请求先发送真实前缀再等待取消或释放，确定性重现活动暂停与断点续传。
func newResumeSource(t *testing.T, ranges bool) (*resumeSource, *httptest.Server) {
	t.Helper()
	source := &resumeSource{payload: bytes.Repeat([]byte("断点内容校验0123456789"), 32768), ranges: ranges, validator: `"version-1"`}
	server := httptest.NewServer(http.HandlerFunc(source.serve))
	t.Cleanup(server.Close)
	return source, server
}

// serve 记录真实数据请求的偏移，取消后停止正文，不用伪造进度替代磁盘验证。
func (s *resumeSource) serve(w http.ResponseWriter, r *http.Request) {
	start, end := int64(0), int64(len(s.payload)-1)
	if s.ranges {
		if _, err := fmt.Sscanf(r.Header.Get("Range"), "bytes=%d-%d", &start, &end); err != nil {
			w.WriteHeader(400)
			return
		}
	}
	probe := r.Header.Get("Range") == "bytes=0-0"
	s.mu.Lock()
	validator := s.validator
	probeGate := s.probeGate
	if !probe {
		s.requests = append(s.requests, resumeRequest{start, end})
	}
	s.mu.Unlock()
	// 继续阶段的探测可被测试暂停，用于验证重复操作和退出取消，不影响第一次创建。
	if probe && probeGate != nil {
		select {
		case <-probeGate:
		case <-r.Context().Done():
			return
		}
	}
	w.Header().Set("Content-Length", fmt.Sprint(end-start+1))
	w.Header().Set("ETag", validator)
	if s.ranges {
		w.Header().Set("Content-Range", fmt.Sprintf("bytes %d-%d/%d", start, end, len(s.payload)))
		w.WriteHeader(206)
	}
	// 发送并刷新一个前缀，让暂停入口遇到已写入但尚未完成的真实连接。
	first := min(end+1, start+1024)
	if _, err := w.Write(s.payload[start:first]); err != nil {
		return
	}
	w.(http.Flusher).Flush()
	if probe {
		return
	}
	for {
		s.mu.Lock()
		released := s.released
		s.mu.Unlock()
		if released {
			break
		}
		select {
		case <-r.Context().Done():
			return
		case <-time.After(5 * time.Millisecond):
		}
	}
	_, _ = w.Write(s.payload[first : end+1])
}

// release 允许后续请求立即完成，并返回暂停前请求数，用于核对继续阶段的真实偏移。
func (s *resumeSource) release() int {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.released = true
	return len(s.requests)
}

// addPartial 创建任务并等待真实字节落盘，确保测试覆盖活动暂停而非只覆盖排队状态。
func addPartial(t *testing.T, m *Manager, raw, directory string) string {
	t.Helper()
	result := m.Add(AddRequest{Submission: "resume-submission", URL: raw + "/file.bin", Directory: directory})
	if result.Error != "" {
		t.Fatal(result)
	}
	waitTasks(t, m, func(items []TaskView) bool { return len(items) > 0 && items[0].Downloaded > 0 })
	return result.ID
}

// checkCompleted 用最终文件哈希确认恢复没有重复字节、空洞或拼接错误。
func checkCompleted(t *testing.T, m *Manager, directory string, payload []byte) {
	t.Helper()
	waitTasks(t, m, func(items []TaskView) bool { return len(items) == 1 && items[0].State == "completed" })
	actual, err := os.ReadFile(filepath.Join(directory, "file.bin"))
	if err != nil || sha256.Sum256(actual) != sha256.Sum256(payload) {
		t.Fatalf("完整文件校验失败：%v", err)
	}
}

// TestPauseResumeAndRestart 公开操作覆盖并发重复暂停、停止后零增长、正常重启和真实续传偏移。
func TestPauseResumeAndRestart(t *testing.T) {
	source, server := newResumeSource(t, true)
	m, data, directory := openTestManager(t)
	id := addPartial(t, m, server.URL, directory)
	var callers sync.WaitGroup
	for range 8 {
		callers.Go(func() {
			if result := m.Pause(id); result.Error != "" {
				t.Error(result)
			}
		})
	}
	callers.Wait()
	before := m.Snapshot().Tasks[0]
	time.Sleep(60 * time.Millisecond)
	if after := m.Snapshot().Tasks[0]; after.State != "paused" || after.Downloaded != before.Downloaded || after.Speed != 0 {
		t.Fatalf("暂停仍变化：%+v", after)
	}
	stopManager(t, m)
	reloaded, err := New(data, directory)
	if err != nil {
		t.Fatal(err)
	}
	defer stopManager(t, reloaded)
	if view := reloaded.Snapshot().Tasks[0]; view.State != "paused" || view.Downloaded != before.Downloaded {
		t.Fatalf("重启断点丢失：%+v", view)
	}
	chunks := reloaded.tasks[0].progress.Snapshot()
	requestIndex := source.release()
	time.Sleep(40 * time.Millisecond)
	source.mu.Lock()
	count := len(source.requests)
	source.mu.Unlock()
	if count != requestIndex {
		t.Fatal("重启自动传输")
	}
	if result := reloaded.Resume(id); result.Error != "" {
		t.Fatal(result)
	}
	checkCompleted(t, reloaded, directory, source.payload)
	// 每块继续请求必须紧接实际前缀；不能悄悄从头重下后仍声称复用了断点。
	source.mu.Lock()
	requests := append([]resumeRequest(nil), source.requests[requestIndex:]...)
	source.mu.Unlock()
	for _, chunk := range chunks {
		if chunk.Complete {
			continue
		}
		found := false
		for _, request := range requests {
			if request.start == chunk.Start+chunk.Downloaded && request.end == chunk.End {
				found = true
			}
		}
		if !found {
			t.Fatalf("未复用分块偏移：%+v", chunk)
		}
	}
	if result := reloaded.Resume(id); result.Error == "" {
		t.Fatal("完成任务被再次继续")
	}
}

// TestQueuedPause 暂停尚未取得槽位的任务，其他任务完成释放槽位后仍不能自动传输它。
func TestQueuedPause(t *testing.T) {
	source, server := newResumeSource(t, true)
	m, _, directory := openTestManager(t)
	defer stopManager(t, m)
	ids := []string{}
	for index := range 4 {
		result := m.Add(AddRequest{Submission: fmt.Sprintf("queued-%02d", index), URL: fmt.Sprintf("%s/task-%d.bin", server.URL, index), Directory: directory})
		if result.Error != "" {
			t.Fatal(result)
		}
		ids = append(ids, result.ID)
	}
	if result := m.Pause(ids[3]); result.Error != "" {
		t.Fatal(result)
	}
	source.release()
	items := waitTasks(t, m, func(items []TaskView) bool {
		return items[0].State == "completed" && items[1].State == "completed" && items[2].State == "completed"
	})
	if items[3].State != "paused" || items[3].Downloaded != 0 {
		t.Fatalf("排队暂停被调度：%+v", items[3])
	}
}

// TestDamagedCheckpointRecovery 覆盖缺失、短块、超长块以及记录落后于磁盘，拒绝静默信任旧计数。
func TestDamagedCheckpointRecovery(t *testing.T) {
	for _, scenario := range []string{"missing", "short", "long", "ahead"} {
		t.Run(scenario, func(t *testing.T) {
			source, server := newResumeSource(t, true)
			m, data, directory := openTestManager(t)
			id := addPartial(t, m, server.URL, directory)
			if result := m.Pause(id); result.Error != "" {
				t.Fatal(result)
			}
			chunks := m.tasks[0].progress.Snapshot()
			index := 0
			for chunks[index].Downloaded == 0 {
				index++
			}
			chunk := chunks[index]
			filename := filepath.Join(data, "chunks", id, fmt.Sprintf("%d.part", index))
			stopManager(t, m)
			switch scenario {
			case "missing":
				if err := os.Remove(filename); err != nil {
					t.Fatal(err)
				}
			case "short":
				if err := os.Truncate(filename, 17); err != nil {
					t.Fatal(err)
				}
			case "long":
				if err := os.Truncate(filename, chunk.End-chunk.Start+2); err != nil {
					t.Fatal(err)
				}
			case "ahead":
				if err := os.WriteFile(filename, source.payload[chunk.Start:chunk.Start+2048], 0600); err != nil {
					t.Fatal(err)
				}
			}
			reloaded, err := New(data, directory)
			if err != nil {
				t.Fatal(err)
			}
			defer stopManager(t, reloaded)
			if view := reloaded.Snapshot().Tasks[0]; view.Notice == "" {
				t.Fatal("分块异常没有反馈")
			}
			source.release()
			result := reloaded.Resume(id)
			if scenario == "long" {
				if result.Error == "" {
					t.Fatal("超长块仍继续")
				}
				info, _ := os.Stat(filename)
				if info.Size() != chunk.End-chunk.Start+2 {
					t.Fatal("异常文件被修改")
				}
				return
			}
			if result.Error != "" {
				t.Fatal(result)
			}
			checkCompleted(t, reloaded, directory, source.payload)
		})
	}
}

// TestResumeSourceAndTargetConflict 源版本变化或已有目标都保持暂停，原有分块和目标不能被覆盖。
func TestResumeSourceAndTargetConflict(t *testing.T) {
	for _, scenario := range []string{"version", "target"} {
		t.Run(scenario, func(t *testing.T) {
			source, server := newResumeSource(t, true)
			m, _, directory := openTestManager(t)
			defer stopManager(t, m)
			id := addPartial(t, m, server.URL, directory)
			if result := m.Pause(id); result.Error != "" {
				t.Fatal(result)
			}
			if scenario == "version" {
				source.mu.Lock()
				source.validator = `"version-2"`
				source.mu.Unlock()
			} else {
				if err := os.WriteFile(filepath.Join(directory, "file.bin"), []byte("原文件"), 0600); err != nil {
					t.Fatal(err)
				}
			}
			before := m.Snapshot().Tasks[0].Downloaded
			if result := m.Resume(id); result.Error == "" {
				t.Fatal("冲突仍恢复")
			}
			if view := m.Snapshot().Tasks[0]; view.State != "paused" || view.Downloaded != before {
				t.Fatalf("冲突修改断点：%+v", view)
			}
			if scenario == "target" {
				actual, _ := os.ReadFile(filepath.Join(directory, "file.bin"))
				if string(actual) != "原文件" {
					t.Fatal("目标被覆盖")
				}
				// 仅移除测试创建的冲突文件；再次继续必须成功且不能带上上一轮错误文案。
				if err := os.Remove(filepath.Join(directory, "file.bin")); err != nil {
					t.Fatal(err)
				}
				source.release()
				if result := m.Resume(id); result.Error != "" || strings.Contains(result.Notice, "失败") {
					t.Fatal(result)
				}
				checkCompleted(t, m, directory, source.payload)
			}
		})
	}
}

// TestResumeWithoutSafeRanges 对无 Range 和无版本标识两种来源完整重下，进度归零且最终文件一致。
func TestResumeWithoutSafeRanges(t *testing.T) {
	for _, ranges := range []bool{false, true} {
		t.Run(fmt.Sprint(ranges), func(t *testing.T) {
			source, server := newResumeSource(t, ranges)
			if ranges {
				source.validator = ""
			}
			m, _, directory := openTestManager(t)
			defer stopManager(t, m)
			id := addPartial(t, m, server.URL, directory)
			if result := m.Pause(id); result.Error != "" {
				t.Fatal(result)
			}
			start := source.release()
			if result := m.Resume(id); result.Error != "" || !strings.Contains(result.Notice, "从头") {
				t.Fatal(result)
			}
			checkCompleted(t, m, directory, source.payload)
			source.mu.Lock()
			requests := append([]resumeRequest(nil), source.requests[start:]...)
			source.mu.Unlock()
			var requested int64
			for _, r := range requests {
				requested += r.end - r.start + 1
			}
			if requested != int64(len(source.payload)) {
				t.Fatalf("未完整重下或重复请求：%d", requested)
			}
		})
	}
}

// TestShutdownFailureAndTimeout 验证超时和保存失败均不释放独占锁，修复后可重复保存退出。
func TestShutdownFailureAndTimeout(t *testing.T) {
	m, data, directory := openTestManager(t)
	// 用受控未结束工作代表仍在落盘的线程，必须等它结束才能进入最终保存。
	m.workers.Add(1)
	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Millisecond)
	defer cancel()
	if err := m.Shutdown(ctx); err == nil {
		t.Fatal("仍有工作却报告退出成功")
	}
	if err := m.Close(); err == nil {
		t.Fatal("超时释放了锁")
	}
	m.workers.Done()
	conflict := filepath.Join(data, "tasks.json")
	if err := os.Mkdir(conflict, 0700); err != nil {
		t.Fatal(err)
	}
	if err := m.Shutdown(context.Background()); err == nil {
		t.Fatal("保存失败却报告退出成功")
	}
	if err := m.Close(); err == nil {
		t.Fatal("保存失败释放了锁")
	}
	if other, err := New(data, directory); err == nil {
		stopManager(t, other)
		t.Fatal("失败退出允许第二实例接管")
	}
	if err := os.Remove(conflict); err != nil {
		t.Fatal(err)
	}
	stopManager(t, m)
}

// TestCrashRecovery 用独立子进程直接结束模拟没有退出回调的中断，父进程重启后核对磁盘并继续。
func TestCrashRecovery(t *testing.T) {
	if data := os.Getenv("OPENTDM_CRASH_DATA"); data != "" {
		m, err := New(data, filepath.Join(data, "downloads"))
		if err != nil {
			t.Fatal(err)
		}
		addPartial(t, m, os.Getenv("OPENTDM_CRASH_URL"), filepath.Join(data, "downloads"))
		// 等待父进程直接终止，绕过 race 运行时 os.Exit 的延时，确保测试真的覆盖突然中断。
		if err := os.WriteFile(filepath.Join(data, "crash-ready"), []byte("ready"), 0600); err != nil {
			t.Fatal(err)
		}
		select {}
	}
	source, server := newResumeSource(t, true)
	data := t.TempDir()
	command := exec.Command(os.Args[0], "-test.run=^TestCrashRecovery$", "-test.v")
	command.Env = append(os.Environ(), "OPENTDM_CRASH_DATA="+data, "OPENTDM_CRASH_URL="+server.URL)
	var output bytes.Buffer
	command.Stdout, command.Stderr = &output, &output
	if err := command.Start(); err != nil {
		t.Fatal(err)
	}
	defer command.Process.Kill()
	deadline := time.Now().Add(5 * time.Second)
	for {
		if _, err := os.Stat(filepath.Join(data, "crash-ready")); err == nil {
			break
		}
		if time.Now().After(deadline) {
			t.Fatal("子进程未准备好中断")
		}
		time.Sleep(10 * time.Millisecond)
	}
	if err := command.Process.Kill(); err != nil {
		t.Fatal(err)
	}
	_ = command.Wait()
	directory := filepath.Join(data, "downloads")
	m, err := New(data, directory)
	if err != nil {
		t.Fatal(err)
	}
	defer stopManager(t, m)
	view := m.Snapshot().Tasks[0]
	if view.State != "paused" || view.Downloaded == 0 {
		t.Fatalf("异常恢复未核对实际块：%+v", view)
	}
	source.release()
	if result := m.Resume(view.ID); result.Error != "" {
		t.Fatal(result)
	}
	checkCompleted(t, m, directory, source.payload)
}

// TestPauseSaveFailure 停止传输后的落盘失败必须可见，保持锁直到用户修复并成功保存退出。
func TestPauseSaveFailure(t *testing.T) {
	_, server := newResumeSource(t, true)
	m, data, directory := openTestManager(t)
	id := addPartial(t, m, server.URL, directory)
	filename := filepath.Join(data, "tasks.json")
	backup := filepath.Join(data, "test-backup.json")
	if err := os.Rename(filename, backup); err != nil {
		t.Fatal(err)
	}
	if err := os.Mkdir(filename, 0700); err != nil {
		t.Fatal(err)
	}
	result := m.Pause(id)
	view := m.Snapshot()
	if result.Error == "" || view.StorageError == "" || view.Tasks[0].Operation != "saveFailed" {
		t.Fatalf("保存失败被误报安全暂停：%+v / %+v", result, view)
	}
	if err := m.Close(); err == nil {
		t.Fatal("失败暂停释放了锁")
	}
	// 恢复仅限本测试制造的任务库冲突，原分块保持不动，然后通过正式退出再次保存。
	if err := os.Remove(filename); err != nil {
		t.Fatal(err)
	}
	if err := os.Rename(backup, filename); err != nil {
		t.Fatal(err)
	}
	stopManager(t, m)
}

// TestResumeCheckingAndShutdown 校验期间拒绝重复继续与暂停，退出可取消真实探测且不会启动下载。
func TestResumeCheckingAndShutdown(t *testing.T) {
	source, server := newResumeSource(t, true)
	m, _, directory := openTestManager(t)
	id := addPartial(t, m, server.URL, directory)
	if result := m.Pause(id); result.Error != "" {
		t.Fatal(result)
	}
	source.mu.Lock()
	source.probeGate = make(chan struct{})
	source.mu.Unlock()
	result := make(chan ActionResult, 1)
	go func() { result <- m.Resume(id) }()
	waitTasks(t, m, func(items []TaskView) bool { return items[0].Operation == "checking" })
	if repeated := m.Resume(id); repeated.Error == "" {
		t.Fatal("重复继续被接收")
	}
	if pause := m.Pause(id); pause.Error == "" {
		t.Fatal("校验中接受了冲突暂停")
	}
	stopManager(t, m)
	if outcome := <-result; outcome.Error == "" {
		t.Fatal("退出时仍声称继续成功")
	}
}
