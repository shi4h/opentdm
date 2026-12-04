package transfer

import (
	"bytes"
	"context"
	"crypto/sha256"
	"errors"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"
	"time"
)

// newTestJob 仅使用测试目录；与生产下载使用同一引擎入口和真实文件合并路径。
func newTestJob(t *testing.T, raw string, meta Metadata) Job {
	t.Helper()
	root := t.TempDir()
	return Job{URL: raw, Directory: root, Filename: "结果.bin", ChunkDirectory: filepath.Join(root, "chunks"), Meta: meta, Progress: NewProgress(meta)}
}

// checkFile 同时比对长度和 SHA-256，避免“任务完成”字段掩盖缺块、重复字节或写入错误。
func checkFile(t *testing.T, job Job, expected []byte) {
	t.Helper()
	actual, err := os.ReadFile(filepath.Join(job.Directory, job.Filename))
	if err != nil {
		t.Fatal(err)
	}
	if len(actual) != len(expected) || sha256.Sum256(actual) != sha256.Sum256(expected) {
		t.Fatal("最终文件长度或 SHA-256 不匹配")
	}
}

// TestRealDownload 验证真实 GET 探测、32 块、八连接上限、进度与完整文件，包括不支持 Range 的降级。
func TestRealDownload(t *testing.T) {
	payload := bytes.Repeat([]byte("下载完整性-0123456789"), 16385)
	for _, ranges := range []bool{true, false} {
		t.Run(fmt.Sprint(ranges), func(t *testing.T) {
			var active, peak, requests atomic.Int32
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				if r.Method != http.MethodGet {
					t.Error("只允许 GET")
					w.WriteHeader(405)
					return
				}
				start, end := int64(0), int64(len(payload)-1)
				if ranges {
					if _, err := fmt.Sscanf(r.Header.Get("Range"), "bytes=%d-%d", &start, &end); err != nil {
						t.Error(err)
						return
					}
				}
				if end > 0 {
					requests.Add(1)
					count := active.Add(1)
					defer active.Add(-1)
					for old := peak.Load(); count > old && !peak.CompareAndSwap(old, count); old = peak.Load() {
					}
				}
				// 小延时保证分块实际重叠传输，不能用配置值声称八路连接已验证。
				w.Header().Set("Content-Length", fmt.Sprint(end-start+1))
				// 并行能力验证必须提供稳定版本；无版本源由独立回归验证单请求降级。
				w.Header().Set("ETag", `"real-v1"`)
				w.Header().Set("Content-Disposition", `attachment; filename="real.bin"`)
				if ranges {
					w.Header().Set("Content-Range", fmt.Sprintf("bytes %d-%d/%d", start, end, len(payload)))
					w.WriteHeader(206)
				}
				if end > 0 {
					time.Sleep(15 * time.Millisecond)
				}
				_, _ = w.Write(payload[start : end+1])
			}))
			defer server.Close()
			e := New()
			defer e.Close()
			meta, err := e.Probe(context.Background(), server.URL)
			if err != nil {
				t.Fatal(err)
			}
			job := newTestJob(t, server.URL, meta)
			if err := e.Run(context.Background(), job); err != nil {
				t.Fatal(err)
			}
			checkFile(t, job, payload)
			if ranges && (peak.Load() != 8 || requests.Load() != 32 || len(job.Progress.Snapshot()) != 32) {
				t.Fatalf("峰值=%d 请求=%d 分块=%d", peak.Load(), requests.Load(), len(job.Progress.Snapshot()))
			}
			if !ranges && len(job.Progress.Snapshot()) != 1 {
				t.Fatal("无 Range 必须单块")
			}
		})
	}
}

// TestInterruptedBodyRetries 移植修复版回归：声明长度与普通 EOF 两种断流，分别验证续传和截断重下。
func TestInterruptedBodyRetries(t *testing.T) {
	for _, ranges := range []bool{true, false} {
		for _, declared := range []bool{true, false} {
			t.Run(fmt.Sprintf("range=%v,length=%v", ranges, declared), func(t *testing.T) {
				payload := []byte("abcdefghijkl")
				var attempts atomic.Int32
				var secondRange string
				server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
					attempt := attempts.Add(1)
					start := 0
					if attempt > 1 && ranges {
						start = 4
					}
					if attempt > 1 {
						secondRange = r.Header.Get("Range")
					}
					if declared || attempt > 1 {
						w.Header().Set("Content-Length", fmt.Sprint(len(payload)-start))
					}
					if ranges {
						w.Header().Set("ETag", `"stable"`)
						w.Header().Set("Content-Range", fmt.Sprintf("bytes %d-11/12", start))
						w.WriteHeader(206)
					}
					// 第一次只发四字节；Flush 阻止服务器自动补一个短 Content-Length。
					if attempt == 1 {
						_, _ = w.Write(payload[:4])
						w.(http.Flusher).Flush()
						return
					}
					_, _ = w.Write(payload[start:])
				}))
				defer server.Close()
				e := New()
				e.RetryDelay = time.Millisecond
				defer e.Close()
				job := newTestJob(t, server.URL, Metadata{Size: 12, Ranges: ranges, Validator: `"stable"`})
				job.Progress = RestoreProgress([]Chunk{{Start: 0, End: 11}})
				if err := e.Run(context.Background(), job); err != nil {
					t.Fatal(err)
				}
				if attempts.Load() != 2 {
					t.Fatalf("预期两次尝试，实际 %d", attempts.Load())
				}
				if ranges && secondRange != "bytes=4-11" || !ranges && secondRange != "" {
					t.Fatalf("错误续传请求 %q", secondRange)
				}
				checkFile(t, job, payload)
			})
		}
	}
}

// TestRejectWrongRange 确认重定向后的响应也被校验，错误区间不能落成“完整文件”。
func TestRejectWrongRange(t *testing.T) {
	for _, kind := range []string{"ignored", "offset", "total", "length", "compressed"} {
		t.Run(kind, func(t *testing.T) {
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				if r.URL.Path != "/target" {
					http.Redirect(w, r, "/target", 302)
					return
				}
				w.Header().Set("Content-Range", "bytes 0-11/12")
				w.Header().Set("Content-Length", "12")
				if kind == "offset" {
					w.Header().Set("Content-Range", "bytes 1-11/12")
				}
				if kind == "total" {
					w.Header().Set("Content-Range", "bytes 0-11/13")
				}
				if kind == "length" {
					w.Header().Set("Content-Length", "13")
				}
				if kind == "compressed" {
					w.Header().Set("Content-Encoding", "gzip")
				}
				if kind != "ignored" {
					w.WriteHeader(206)
				}
				_, _ = w.Write([]byte("abcdefghijkl"))
			}))
			defer server.Close()
			e := New()
			defer e.Close()
			job := newTestJob(t, server.URL, Metadata{Size: 12, Ranges: true, Validator: `"stable"`})
			job.Progress = RestoreProgress([]Chunk{{Start: 0, End: 11}})
			if err := e.Run(context.Background(), job); err == nil {
				t.Fatal("错误响应应失败")
			}
			if _, err := os.Stat(filepath.Join(job.Directory, job.Filename)); !os.IsNotExist(err) {
				t.Fatal("错误响应生成了最终文件")
			}
		})
	}
}

// TestMergeConflictThenRetry 覆盖所有块完整但合并失败后的重试；已有文件不变且不会跳过再次合并。
func TestMergeConflictThenRetry(t *testing.T) {
	payload := []byte("complete file")
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Length", fmt.Sprint(len(payload)))
		_, _ = w.Write(payload)
	}))
	defer server.Close()
	e := New()
	defer e.Close()
	job := newTestJob(t, server.URL, Metadata{Size: int64(len(payload))})
	target := filepath.Join(job.Directory, job.Filename)
	job.Merging = func() {
		if err := os.WriteFile(target, []byte("原有文件"), 0o600); err != nil {
			t.Error(err)
		}
	}
	if err := e.Run(context.Background(), job); err == nil {
		t.Fatal("应报告目标冲突")
	}
	existing, _ := os.ReadFile(target)
	if string(existing) != "原有文件" {
		t.Fatal("覆盖了已有文件")
	}
	// 仅移除本测试生成的冲突样本；保留已下载的块进行真正的合并重试。
	if err := os.Remove(target); err != nil {
		t.Fatal(err)
	}
	job.Merging = nil
	if err := e.Run(context.Background(), job); err != nil {
		t.Fatal(err)
	}
	checkFile(t, job, payload)
}

// TestRetriesBoundedAndCancelable 验证持续故障最多三次尝试，用户取消不需要等待退避结束。
func TestRetriesBoundedAndCancelable(t *testing.T) {
	var attempts atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { attempts.Add(1); w.WriteHeader(503) }))
	defer server.Close()
	e := New()
	e.RetryDelay = time.Millisecond
	defer e.Close()
	job := newTestJob(t, server.URL, Metadata{Size: 12})
	if err := e.Run(context.Background(), job); err == nil || attempts.Load() != 3 {
		t.Fatalf("重试预算错误：%v / %d", err, attempts.Load())
	}
	e.RetryDelay = time.Minute
	ctx, cancel := context.WithTimeout(context.Background(), 50*time.Millisecond)
	defer cancel()
	started := time.Now()
	if err := e.Run(ctx, job); err == nil || time.Since(started) > time.Second {
		t.Fatal("取消没有中断等待")
	}
}

// TestIdleTimeoutRetries 覆盖响应头已到但正文停滞的连接，超时必须有限重试而非永久挂起。
func TestIdleTimeoutRetries(t *testing.T) {
	var attempts atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		attempts.Add(1)
		w.Header().Set("Content-Length", "12")
		w.WriteHeader(200)
		w.(http.Flusher).Flush()
		<-r.Context().Done()
	}))
	defer server.Close()
	e := New()
	e.RetryDelay = time.Millisecond
	e.IdleTimeout = 15 * time.Millisecond
	defer e.Close()
	job := newTestJob(t, server.URL, Metadata{Size: 12})
	if err := e.Run(context.Background(), job); err == nil || attempts.Load() != 3 {
		t.Fatalf("停滞连接重试错误：%v 次数%d", err, attempts.Load())
	}
}

// TestMissingChunkRejectsMerge 防止保存记录声称完整而分块丢失时产生空文件或短文件。
func TestMissingChunkRejectsMerge(t *testing.T) {
	job := newTestJob(t, "http://unused.invalid", Metadata{Size: 12})
	job.Progress = RestoreProgress([]Chunk{{Start: 0, End: 11, Downloaded: 12, Complete: true}})
	e := New()
	defer e.Close()
	err := e.Run(context.Background(), job)
	if err == nil || !strings.Contains(err.Error(), "分块") {
		t.Fatalf("应拒绝缺失分块：%v", err)
	}
}

// TestCancelAtMerge 保证退出在合并阶段到达时不发布半成品，保留完整分块供重启后重新合并。
func TestCancelAtMerge(t *testing.T) {
	payload := []byte("合并中取消后仍可恢复完整文件")
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Length", fmt.Sprint(len(payload)))
		_, _ = w.Write(payload)
	}))
	defer server.Close()
	e := New()
	defer e.Close()
	job := newTestJob(t, server.URL, Metadata{Size: int64(len(payload))})
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	job.Merging = cancel
	if err := e.Run(ctx, job); !errors.Is(err, context.Canceled) {
		t.Fatalf("合并取消被误报成功：%v", err)
	}
	if _, err := os.Stat(filepath.Join(job.Directory, job.Filename)); !os.IsNotExist(err) {
		t.Fatal("取消合并产生了最终文件")
	}
	// 重试只重做合并，测试源关闭后仍能生成字节正确的文件。
	server.Close()
	job.Merging = nil
	if err := e.Run(context.Background(), job); err != nil {
		t.Fatal(err)
	}
	checkFile(t, job, payload)
}
