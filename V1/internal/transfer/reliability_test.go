package transfer

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"sync/atomic"
	"testing"
	"time"
)

// TestProgressSurvivesFourthAttempt 验证同版本的有效前缀不会因第三次断流就放弃，第四次能续传完成。
func TestProgressSurvivesFourthAttempt(t *testing.T) {
	payload := []byte("abcdefghijkl")
	var attempts atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		var start, end int
		fmt.Sscanf(r.Header.Get("Range"), "bytes=%d-%d", &start, &end)
		w.Header().Set("Content-Length", fmt.Sprint(end-start+1))
		w.Header().Set("Content-Range", fmt.Sprintf("bytes %d-%d/12", start, end))
		w.Header().Set("ETag", `"stable"`)
		w.WriteHeader(206)
		// 三次均写入有效字节后断流；第四次只应请求剩余三字节。
		if attempts.Add(1) <= 3 {
			_, _ = w.Write(payload[start : start+3])
			w.(http.Flusher).Flush()
			return
		}
		_, _ = w.Write(payload[start : end+1])
	}))
	defer server.Close()
	engine := New()
	defer engine.Close()
	engine.RetryDelay = time.Millisecond
	job := newTestJob(t, server.URL, Metadata{Size: 12, Ranges: true, Validator: `"stable"`})
	job.Progress = RestoreProgress([]Chunk{{Start: 0, End: 11}})
	if err := engine.Run(context.Background(), job); err != nil {
		t.Fatalf("有效进展仍被三次预算截断：%v", err)
	}
	if attempts.Load() != 4 {
		t.Fatalf("实际尝试=%d", attempts.Load())
	}
	checkFile(t, job, payload)
}

// TestUnversionedSourceRestartsWholeResponse 真实源在断流后换内容，最终文件必须完整来自新响应。
func TestUnversionedSourceRestartsWholeResponse(t *testing.T) {
	oldPayload, newPayload := bytes.Repeat([]byte("a"), 384), bytes.Repeat([]byte("b"), 384)
	var attempts atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		var start, end int
		fmt.Sscanf(r.Header.Get("Range"), "bytes=%d-%d", &start, &end)
		w.Header().Set("Content-Length", fmt.Sprint(end-start+1))
		w.Header().Set("Content-Range", fmt.Sprintf("bytes %d-%d/384", start, end))
		w.WriteHeader(206)
		if r.Header.Get("Range") == "bytes=0-0" {
			_, _ = w.Write(oldPayload[:1])
			return
		}
		// 旧实现会把此旧前缀与后续新内容拼起来；安全重试必须重新请求整个文件。
		if attempts.Add(1) == 1 {
			_, _ = w.Write(oldPayload[start : start+4])
			w.(http.Flusher).Flush()
			return
		}
		_, _ = w.Write(newPayload[start : end+1])
	}))
	defer server.Close()
	engine := New()
	defer engine.Close()
	engine.RetryDelay = time.Millisecond
	meta, err := engine.Probe(context.Background(), server.URL)
	if err != nil {
		t.Fatal(err)
	}
	job := newTestJob(t, server.URL, meta)
	if err := engine.Run(context.Background(), job); err != nil {
		t.Fatal(err)
	}
	checkFile(t, job, newPayload)
	if attempts.Load() != 2 || len(job.Progress.Snapshot()) != 1 {
		t.Fatal("无版本标识仍在分块拼接")
	}
}

// TestRetryAfterDoesNotRequestEarly 用短上下文验证秒数和日期等待均不会被本地毫秒退避截短。
func TestRetryAfterDoesNotRequestEarly(t *testing.T) {
	for _, value := range []string{"60", time.Now().Add(time.Minute).UTC().Format(http.TimeFormat)} {
		t.Run(value, func(t *testing.T) {
			var attempts atomic.Int32
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				attempts.Add(1)
				w.Header().Set("Retry-After", value)
				w.WriteHeader(429)
			}))
			defer server.Close()
			engine := New()
			defer engine.Close()
			engine.RetryDelay = time.Millisecond
			ctx, cancel := context.WithTimeout(context.Background(), 100*time.Millisecond)
			defer cancel()
			err := engine.Run(ctx, newTestJob(t, server.URL, Metadata{Size: 12}))
			if !errors.Is(err, context.DeadlineExceeded) || attempts.Load() != 1 {
				t.Fatalf("提前重试或未响应取消：次数=%d，错误=%v", attempts.Load(), err)
			}
		})
	}
}

// TestLegacyUnversionedChunksPreserved 防止旧分块仅凭长度完整就被合并或清空；拒绝时保留原字节。
func TestLegacyUnversionedChunksPreserved(t *testing.T) {
	job := newTestJob(t, "http://unused.invalid", Metadata{Size: 8, Ranges: true})
	job.Progress = RestoreProgress([]Chunk{{Start: 0, End: 3, Downloaded: 4, Complete: true}, {Start: 4, End: 7, Downloaded: 4, Complete: true}})
	if err := os.MkdirAll(job.ChunkDirectory, 0700); err != nil {
		t.Fatal(err)
	}
	for i := range 2 {
		if err := os.WriteFile(chunkPath(job.ChunkDirectory, i), []byte("keep"), 0600); err != nil {
			t.Fatal(err)
		}
	}
	engine := New()
	defer engine.Close()
	if err := engine.Run(context.Background(), job); err == nil {
		t.Fatal("旧的无版本多块被错误认定完整")
	}
	for i := range 2 {
		data, err := os.ReadFile(chunkPath(job.ChunkDirectory, i))
		if err != nil || string(data) != "keep" {
			t.Fatal("旧分块被修改")
		}
	}
	if _, err := os.Stat(filepath.Join(job.Directory, job.Filename)); !os.IsNotExist(err) {
		t.Fatal("不应发布旧分块")
	}
}
