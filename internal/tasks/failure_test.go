package tasks

import (
	"bytes"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"opentdm/internal/transfer"
)

type failureSource struct {
	payload     []byte
	ranges      bool
	mode        atomic.Int32
	probeDenied atomic.Bool
	mu          sync.Mutex
	requests    []resumeRequest
	counts      map[string]int
}

// newFailureSource 用可控响应覆盖拒绝访问、错误 Range、断流与短暂服务故障，恢复时仍是同一资源版本。
func newFailureSource(t *testing.T, ranges bool) (*failureSource, *httptest.Server) {
	t.Helper()
	source := &failureSource{payload: bytes.Repeat([]byte("失败重试内容0123456789"), 32768), ranges: ranges, counts: make(map[string]int)}
	server := httptest.NewServer(http.HandlerFunc(source.serve))
	t.Cleanup(server.Close)
	return source, server
}

// serve 只在正文传输故障，元数据默认可探测；每次请求真实写入确定字节，便于校验续传偏移。
func (s *failureSource) serve(w http.ResponseWriter, r *http.Request) {
	probe := r.Header.Get("Range") == "bytes=0-0"
	if probe && s.probeDenied.Load() {
		w.WriteHeader(403)
		return
	}
	start, end := int64(0), int64(len(s.payload)-1)
	if s.ranges {
		if _, err := fmt.Sscanf(r.Header.Get("Range"), "bytes=%d-%d", &start, &end); err != nil {
			w.WriteHeader(400)
			return
		}
	}
	mode := s.mode.Load()
	count := 0
	if !probe {
		s.mu.Lock()
		s.requests = append(s.requests, resumeRequest{start, end})
		s.counts[r.Header.Get("Range")]++
		count = s.counts[r.Header.Get("Range")]
		s.mu.Unlock()
		if mode == 0 || mode == 5 && count == 1 {
			w.WriteHeader(503)
			return
		}
		if mode == 2 {
			w.WriteHeader(403)
			return
		}
	}
	// 人为断流保留声明长度，验证提前 EOF 和部分字节都走有限重试路径。
	if !probe && mode == 4 {
		connection, _, err := w.(http.Hijacker).Hijack()
		if err != nil {
			return
		}
		defer connection.Close()
		status, rangeHeader := "200 OK", ""
		if s.ranges {
			status = "206 Partial Content"
			rangeHeader = fmt.Sprintf("Content-Range: bytes %d-%d/%d\r\n", start, end, len(s.payload))
		}
		fmt.Fprintf(connection, "HTTP/1.1 %s\r\nContent-Length: %d\r\nETag: \"failure-v1\"\r\n%sConnection: close\r\n\r\n", status, end-start+1, rangeHeader)
		_, _ = connection.Write(s.payload[start:min(end+1, start+1024)])
		return
	}
	w.Header().Set("Content-Length", fmt.Sprint(end-start+1))
	w.Header().Set("ETag", `"failure-v1"`)
	if s.ranges {
		responseStart := start
		if !probe && mode == 3 {
			responseStart++
		}
		w.Header().Set("Content-Range", fmt.Sprintf("bytes %d-%d/%d", responseStart, end, len(s.payload)))
		w.WriteHeader(206)
	}
	_, _ = w.Write(s.payload[start : end+1])
}

// addFailing 接通正式新增入口后等待失败事实，凭据仅为测试常量，不引用真实下载链接。
func addFailing(t *testing.T, m *Manager, serverURL, directory string) TaskView {
	t.Helper()
	raw := strings.Replace(serverURL, "http://", "http://fixture-user:fixture-password@", 1) + "/file.bin?token=fixture-secret"
	result := m.Add(AddRequest{Submission: "failure-submit", URL: raw, Directory: directory})
	if result.Error != "" {
		t.Fatal(result)
	}
	return waitTasks(t, m, func(items []TaskView) bool { return len(items) == 1 && items[0].State == "failed" })[0]
}

// TestFailureReloadAndRetry 验证断流错误落盘、重启仍可诊断，多个重试请求只恢复原任务一次。
func TestFailureReloadAndRetry(t *testing.T) {
	for _, ranges := range []bool{true, false} {
		t.Run(fmt.Sprint(ranges), func(t *testing.T) {
			source, server := newFailureSource(t, ranges)
			source.mode.Store(4)
			m, data, directory := openTestManager(t)
			m.engine.RetryDelay = time.Millisecond
			failed := addFailing(t, m, server.URL, directory)
			// 可续传前缀每次都有进展，使用总预算；不能续传时三次完整失败即停止。
			attempts := 3
			if ranges {
				attempts = transfer.MaxChunkAttempts
			}
			if failed.ErrorStage != "读取数据" || failed.ErrorAttempts != attempts || failed.ErrorAttemptLimit != transfer.MaxChunkAttempts || failed.ErrorChunk == 0 || failed.ErrorAt.IsZero() || failed.Retry.Waiting != 0 {
				t.Fatalf("错误信息不完整：%+v", failed)
			}
			if _, err := os.Stat(filepath.Join(directory, "file.bin")); !os.IsNotExist(err) {
				t.Fatal("断流生成了完整文件")
			}
			diagnostic, err := m.Diagnostic(failed.ID)
			if err != nil {
				t.Fatal(err)
			}
			for _, secret := range []string{"fixture-user", "fixture-password", "fixture-secret", server.URL, "token="} {
				if strings.Contains(diagnostic, secret) {
					t.Fatalf("诊断泄露：%s", secret)
				}
			}
			stopManager(t, m)
			source.mu.Lock()
			before := len(source.requests)
			source.mu.Unlock()
			reloaded, err := New(data, directory)
			if err != nil {
				t.Fatal(err)
			}
			defer stopManager(t, reloaded)
			view := reloaded.Snapshot().Tasks[0]
			if view.Error != failed.Error || !view.ErrorAt.Equal(failed.ErrorAt) || view.ErrorStage != failed.ErrorStage || view.ErrorAttemptLimit != failed.ErrorAttemptLimit || view.State != "failed" {
				t.Fatalf("失败重启信息丢失：%+v", view)
			}
			time.Sleep(40 * time.Millisecond)
			source.mu.Lock()
			after := len(source.requests)
			source.mu.Unlock()
			if before != after {
				t.Fatal("失败重启自动下载")
			}
			chunks := reloaded.tasks[0].progress.Snapshot()
			source.mode.Store(1)
			var accepted atomic.Int32
			var callers sync.WaitGroup
			for range 20 {
				callers.Go(func() {
					if result := reloaded.Retry(failed.ID); result.Error == "" {
						accepted.Add(1)
					}
				})
			}
			callers.Wait()
			checkCompleted(t, reloaded, directory, source.payload)
			if accepted.Load() != 1 || len(reloaded.Snapshot().Tasks) != 1 {
				t.Fatal("重试重复创建或派发任务")
			}
			if view := reloaded.Snapshot().Tasks[0]; view.Error != "" || !view.ErrorAt.IsZero() || view.ErrorAttemptLimit != 0 {
				t.Fatal("完成后仍有过期错误")
			}
			// Range 复用每个已写前缀，无 Range 则必须完整重下，不能累加旧字节。
			source.mu.Lock()
			requests := append([]resumeRequest(nil), source.requests[before:]...)
			source.mu.Unlock()
			if !ranges {
				if len(requests) != 1 || requests[0].start != 0 {
					t.Fatal("无 Range 没有从头下载")
				}
				return
			}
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
					t.Fatalf("未复用断点：%+v", chunk)
				}
			}
		})
	}
}

// TestFailureKinds 区分访问拒绝、区间错误和耗尽预算，不能把永久错误反复自动请求。
func TestFailureKinds(t *testing.T) {
	for _, test := range []struct {
		mode     int32
		stage    string
		attempts int
	}{{0, "请求下载", 3}, {2, "请求下载", 1}, {3, "校验响应", 1}} {
		t.Run(fmt.Sprint(test.mode), func(t *testing.T) {
			source, server := newFailureSource(t, true)
			source.mode.Store(test.mode)
			m, _, directory := openTestManager(t)
			defer stopManager(t, m)
			m.engine.RetryDelay = time.Millisecond
			failed := addFailing(t, m, server.URL, directory)
			if failed.ErrorStage != test.stage || failed.ErrorAttempts != test.attempts {
				t.Fatalf("错误分类或预算错误：%+v", failed)
			}
		})
	}
}

// TestAutomaticRetrySnapshot 验证等待提示来自实际退避，短暂故障可自动恢复且不会留下永久失败信息。
func TestAutomaticRetrySnapshot(t *testing.T) {
	source, server := newFailureSource(t, true)
	source.mode.Store(5)
	m, _, directory := openTestManager(t)
	defer stopManager(t, m)
	m.engine.RetryDelay = 150 * time.Millisecond
	result := m.Add(AddRequest{Submission: "auto-retry-submit", URL: server.URL + "/file.bin", Directory: directory})
	if result.Error != "" {
		t.Fatal(result)
	}
	view := waitTasks(t, m, func(items []TaskView) bool { return len(items) == 1 && items[0].Retry.Waiting > 0 })[0]
	if view.State != "downloading" || view.Retry.Attempt != 2 || view.Retry.At.IsZero() {
		t.Fatalf("退避信息错误：%+v", view)
	}
	checkCompleted(t, m, directory, source.payload)
	if view := m.Snapshot().Tasks[0]; view.Error != "" || view.Retry.Waiting != 0 {
		t.Fatal("成功后仍显示重试错误")
	}
}

// TestRetryValidationPersists 最新手动重试的源校验失败也持久化，修复后可再次重试同一任务。
func TestRetryValidationPersists(t *testing.T) {
	source, server := newFailureSource(t, true)
	m, data, directory := openTestManager(t)
	m.engine.RetryDelay = time.Millisecond
	failed := addFailing(t, m, server.URL, directory)
	source.probeDenied.Store(true)
	if result := m.Retry(failed.ID); result.Error == "" {
		t.Fatal("校验拒绝被误报接收")
	}
	updated := m.Snapshot().Tasks[0]
	if updated.ErrorStage != "探测下载源" || !updated.ErrorAt.After(failed.ErrorAt) || !strings.Contains(updated.Error, "403") {
		t.Fatalf("校验错误未更新：%+v", updated)
	}
	stopManager(t, m)
	reloaded, err := New(data, directory)
	if err != nil {
		t.Fatal(err)
	}
	defer stopManager(t, reloaded)
	if view := reloaded.Snapshot().Tasks[0]; view.Error != updated.Error || !view.ErrorAt.Equal(updated.ErrorAt) {
		t.Fatal("重启丢失最新校验错误")
	}
	source.probeDenied.Store(false)
	source.mode.Store(1)
	if result := reloaded.Retry(failed.ID); result.Error != "" {
		t.Fatal(result)
	}
	checkCompleted(t, reloaded, directory, source.payload)
}

// TestPauseAutomaticRetry 用户暂停可立即打断长退避，等待计数随工作结束清零，之后不再请求。
func TestPauseAutomaticRetry(t *testing.T) {
	_, server := newFailureSource(t, true)
	m, _, directory := openTestManager(t)
	defer stopManager(t, m)
	m.engine.RetryDelay = time.Minute
	result := m.Add(AddRequest{Submission: "pause-retry-submit", URL: server.URL + "/file.bin", Directory: directory})
	if result.Error != "" {
		t.Fatal(result)
	}
	waitTasks(t, m, func(items []TaskView) bool { return items[0].Retry.Waiting > 0 })
	started := time.Now()
	if result := m.Pause(result.ID); result.Error != "" {
		t.Fatal(result)
	}
	if time.Since(started) > time.Second || m.Snapshot().Tasks[0].Retry.Waiting != 0 {
		t.Fatal("暂停没有及时结束退避")
	}
}

// TestRetryCompleteChunks 验证完整块与 Range 能力无关，发布失败重试不能丢弃整份已下载内容。
func TestRetryCompleteChunks(t *testing.T) {
	for _, ranges := range []bool{true, false} {
		t.Run(fmt.Sprint(ranges), func(t *testing.T) { checkRetryCompleteChunks(t, ranges) })
	}
}

// checkRetryCompleteChunks 用实际目标冲突保留完整块，修复后核对文件及正文请求数。
func checkRetryCompleteChunks(t *testing.T, ranges bool) {
	t.Helper()
	source, server := newResumeSource(t, ranges)
	m, _, directory := openTestManager(t)
	defer stopManager(t, m)
	id := addPartial(t, m, server.URL, directory)
	target := filepath.Join(directory, "file.bin")
	if err := os.WriteFile(target, []byte("占位原文件"), 0600); err != nil {
		t.Fatal(err)
	}
	source.release()
	failed := waitTasks(t, m, func(items []TaskView) bool { return items[0].State == "failed" })[0]
	if failed.ErrorStage != "发布文件" || failed.Downloaded != failed.Size {
		t.Fatalf("未保留完整分块：%+v", failed)
	}
	if result := m.Retry(id); result.Error == "" {
		t.Fatal("重试覆盖了目标")
	}
	actual, _ := os.ReadFile(target)
	if string(actual) != "占位原文件" {
		t.Fatal("原目标改变")
	}
	if err := os.Remove(target); err != nil {
		t.Fatal(err)
	}
	source.mu.Lock()
	before := len(source.requests)
	source.mu.Unlock()
	if result := m.Retry(id); result.Error != "" || !strings.Contains(result.Notice, "重新合并") {
		t.Fatal(result)
	}
	checkCompleted(t, m, directory, source.payload)
	source.mu.Lock()
	after := len(source.requests)
	source.mu.Unlock()
	if before != after {
		t.Fatal("完整分块仍被重新下载")
	}
}
