package transfer

import (
	"bytes"
	"context"
	"fmt"
	"net/http"
	"net/http/httptest"
	"sync/atomic"
	"testing"
	"time"
)

// TestConfiguredConnections 通过服务端实际重叠请求验证四档上限，不以配置值或分块数量冒充并发。
func TestConfiguredConnections(t *testing.T) {
	for _, connections := range []int{1, 8, 16, 32} {
		t.Run(fmt.Sprint(connections), func(t *testing.T) {
			payload := bytes.Repeat([]byte("connections-0123456789"), 16384)
			var active, peak, requests atomic.Int32
			firstWave := make(chan struct{})
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				var start, end int
				if r.Method != http.MethodGet {
					t.Error("非 GET 请求")
					w.WriteHeader(405)
					return
				}
				fmt.Sscanf(r.Header.Get("Range"), "bytes=%d-%d", &start, &end)
				w.Header().Set("Content-Length", fmt.Sprint(end-start+1))
				w.Header().Set("Content-Range", fmt.Sprintf("bytes %d-%d/%d", start, end, len(payload)))
				w.Header().Set("ETag", `"connections-v1"`)
				if end > 0 {
					current := active.Add(1)
					defer active.Add(-1)
					for old := peak.Load(); current > old && !peak.CompareAndSwap(old, current); old = peak.Load() {
					}
					if requests.Add(1) == int32(connections) {
						close(firstWave)
					}
					// 首轮全部实际进入处理后才发正文，固定峰值信号，避免依赖机器快慢。
					select {
					case <-firstWave:
					case <-r.Context().Done():
						return
					}
				}
				w.WriteHeader(206)
				_, _ = w.Write(payload[start : end+1])
			}))
			defer server.Close()
			engine := New()
			defer engine.Close()
			ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
			defer cancel()
			meta, err := engine.Probe(ctx, server.URL)
			if err != nil {
				t.Fatal(err)
			}
			job := newTestJob(t, server.URL, meta)
			job.Connections = connections
			if err := engine.Run(ctx, job); err != nil {
				t.Fatal(err)
			}
			checkFile(t, job, payload)
			if int(peak.Load()) != connections || requests.Load() != 32 || active.Load() != 0 {
				t.Fatalf("配置=%d，真实峰值=%d，请求=%d", connections, peak.Load(), requests.Load())
			}
			t.Logf("配置 %d 路，服务端峰值 %d，32 个分块内容一致", connections, peak.Load())
		})
	}
}

// TestUnsafeSourceConnectionFallback 无安全续传来源即使配置三十二路也只发完整单响应，不扩散混拼风险。
func TestUnsafeSourceConnectionFallback(t *testing.T) {
	var requests atomic.Int32
	payload := bytes.Repeat([]byte("single"), 1024)
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		requests.Add(1)
		w.Header().Set("Content-Length", fmt.Sprint(len(payload)))
		_, _ = w.Write(payload)
	}))
	defer server.Close()
	engine := New()
	defer engine.Close()
	job := newTestJob(t, server.URL, Metadata{Size: int64(len(payload))})
	job.Connections = 32
	if err := engine.Run(context.Background(), job); err != nil {
		t.Fatal(err)
	}
	checkFile(t, job, payload)
	if requests.Load() != 1 || len(job.Progress.Snapshot()) != 1 {
		t.Fatal("单请求降级失败")
	}
	for _, invalid := range []int{-1, 33} {
		job.Connections = invalid
		if err := engine.Run(context.Background(), job); err == nil {
			t.Fatal("引擎接受非法配置")
		}
	}
}
