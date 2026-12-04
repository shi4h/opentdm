package transfer

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync/atomic"
	"testing"
	"time"
)

// TestRetryHardLimits 用实际断流验证零进展三次停止，一字节进展也不能逃过十二次总上限。
func TestRetryHardLimits(t *testing.T) {
	for _, written := range []int64{0, 1} {
		t.Run(fmt.Sprint(written), func(t *testing.T) {
			var attempts atomic.Int32
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				var start, end int64
				fmt.Sscanf(r.Header.Get("Range"), "bytes=%d-%d", &start, &end)
				attempts.Add(1)
				w.Header().Set("Content-Length", fmt.Sprint(end-start+1))
				w.Header().Set("Content-Range", fmt.Sprintf("bytes %d-%d/128", start, end))
				w.WriteHeader(206)
				// 每轮最多推进一字节，总文件始终没有下载完，专门检查有限预算。
				_, _ = w.Write(bytes.Repeat([]byte("x"), int(written)))
				w.(http.Flusher).Flush()
			}))
			defer server.Close()
			engine := New()
			defer engine.Close()
			engine.RetryDelay = time.Millisecond
			job := newTestJob(t, server.URL, Metadata{Size: 128, Ranges: true, Validator: `"v1"`})
			job.Progress = RestoreProgress([]Chunk{{Start: 0, End: 127}})
			err := engine.Run(context.Background(), job)
			want := MaxNoProgressFailures
			if written > 0 {
				want = MaxChunkAttempts
			}
			_, chunk, count := FailureDetails(err)
			if !errors.Is(err, io.ErrUnexpectedEOF) || int(attempts.Load()) != want || count != want || chunk != 1 || FailureAttemptLimit(err) != MaxChunkAttempts {
				t.Fatalf("预算事实错误：请求=%d，尝试=%d，错误=%v", attempts.Load(), count, err)
			}
			if job.Progress.Snapshot()[0].Downloaded != int64(want)*written || job.Progress.RetrySnapshot().Waiting != 0 {
				t.Fatal("断点或等待状态错误")
			}
		})
	}
}

// TestRetryAfterParsing 固定时钟覆盖合法日期、秒数、非法值及溢出，避免真实长等待和边界偶发性。
func TestRetryAfterParsing(t *testing.T) {
	now := time.Date(2026, 12, 1, 0, 0, 0, 0, time.UTC)
	for _, test := range []struct {
		value string
		after time.Duration
	}{
		{"60", time.Minute}, {"0", 0}, {now.Add(time.Minute).Format(http.TimeFormat), time.Minute},
		{"999999999999999999999999999999", time.Duration((1<<63-1)/int64(time.Second)) * time.Second},
	} {
		if got := parseRetryAfter(test.value, now); !got.Equal(now.Add(test.after)) {
			t.Fatalf("等待解析错误 %q: %v", test.value, got)
		}
	}
	for _, value := range []string{"", "-1", "+3", "1.5", "not-a-date", now.Add(-time.Minute).Format(http.TimeFormat)} {
		if !parseRetryAfter(value, now).IsZero() {
			t.Fatalf("非法或过期值未回退：%q", value)
		}
	}
}

// TestRetryWaitBudget 不缩短服务端要求；超预算直接停止，累计预算也不因取得进展被重置。
func TestRetryWaitBudget(t *testing.T) {
	var attempts atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		attempts.Add(1)
		w.Header().Set("Retry-After", "999999999999999999999999999999")
		w.WriteHeader(503)
	}))
	defer server.Close()
	engine := New()
	defer engine.Close()
	ctx, cancel := context.WithTimeout(context.Background(), time.Second)
	defer cancel()
	err := engine.Run(ctx, newTestJob(t, server.URL, Metadata{Size: 12}))
	if err == nil || !strings.Contains(err.Error(), "等待超出") || attempts.Load() != 1 {
		t.Fatalf("超长等待没有明确停止：%v", err)
	}
	// 单独验证累计额度状态，真实传输不应被测试迫使等待十分钟。
	budget := retryBudget{waited: MaxRetryWait - time.Second}
	if delay, reason := budget.next(io.ErrUnexpectedEOF, 2, true, 2*time.Second); delay != 0 || reason == "" {
		t.Fatal("有进展错误重置了等待硬上限")
	}
}

type credentialErrorTransport struct{}

// RoundTrip 仅回显测试常量，模拟底层库把 URL 中的凭据片段写进错误，验证真正的日志边界。
func (credentialErrorTransport) RoundTrip(*http.Request) (*http.Response, error) {
	return nil, errors.New("fixture-user fixture-password fixture-query Authorization: Bearer fixture-header")
}

// TestAttemptLogRedaction 通过实际请求失败路径检查日志包含定位信息且不泄露任何测试凭据。
func TestAttemptLogRedaction(t *testing.T) {
	var output bytes.Buffer
	previous := slog.Default()
	slog.SetDefault(slog.New(slog.NewTextHandler(&output, nil)))
	defer slog.SetDefault(previous)
	engine := New()
	defer engine.Close()
	engine.client = &http.Client{Transport: credentialErrorTransport{}}
	raw := "http://fixture-user:fixture-password@example.invalid/file?token=fixture-query"
	job := newTestJob(t, raw, Metadata{Size: 12})
	job.ID = "test-task"
	if err := engine.Run(context.Background(), job); err == nil {
		t.Fatal("应返回模拟失败")
	}
	log := output.String()
	for _, value := range []string{"test-task", "chunk=1", "attempt=1", "attemptLimit=12", "start=0", "written=0", "elapsed=", "stopReason="} {
		if !strings.Contains(log, value) {
			t.Fatalf("日志缺少定位字段：%s", value)
		}
	}
	for _, secret := range []string{raw, "fixture-user", "fixture-password", "fixture-query", "fixture-header"} {
		if strings.Contains(log, secret) {
			t.Fatal("日志泄露测试凭据")
		}
	}
}

// TestResponseVersionMismatch 拦截错误忽略 If-Range 却回传另一版本的服务端，不能写入任何正文。
func TestResponseVersionMismatch(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Length", "12")
		w.Header().Set("Content-Range", "bytes 0-11/12")
		w.Header().Set("ETag", `"changed"`)
		w.WriteHeader(206)
		_, _ = w.Write([]byte("abcdefghijkl"))
	}))
	defer server.Close()
	engine := New()
	defer engine.Close()
	job := newTestJob(t, server.URL, Metadata{Size: 12, Ranges: true, Validator: `"original"`})
	job.Progress = RestoreProgress([]Chunk{{Start: 0, End: 11}})
	err := engine.Run(context.Background(), job)
	if err == nil || !strings.Contains(err.Error(), "版本") || job.Progress.Snapshot()[0].Downloaded != 0 {
		t.Fatalf("版本变化未在写入前拒绝：%v", err)
	}
}

// TestValidatorSafety 验证弱标签和畸形标识不触发多请求拼接，合法强标签及时间仍保留原续传能力。
func TestValidatorSafety(t *testing.T) {
	for _, value := range []string{"", `W/"weak"`, `"bad"quote"`, "\"bad\tvalue\"", "not-a-date"} {
		if (Metadata{Ranges: true, Validator: value}).CanResume() {
			t.Fatalf("接受不可信标识：%q", value)
		}
	}
	for _, value := range []string{`"strong"`, `""`, "Tue, 01 Dec 2026 00:00:00 GMT"} {
		if !(Metadata{Ranges: true, Validator: value}).CanResume() {
			t.Fatalf("拒绝合法标识：%q", value)
		}
	}
}
