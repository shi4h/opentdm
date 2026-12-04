// 联合验收来源仅监听回环，以确定性流提供真实 100 GiB 和受限速的性能样本，不生成源文件副本。
package main

import (
	"encoding/binary"
	"encoding/csv"
	"encoding/json"
	"flag"
	"fmt"
	"net/http"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"
)

const blockSize = 1024 * 1024
const largeSize int64 = 100 * 1024 * 1024 * 1024

var pattern = make([]byte, blockSize)

type source struct {
	directory              string
	mu                     sync.Mutex
	active, peak, requests int
	sent                   int64
	fast                   atomic.Bool
	dropped                atomic.Bool
}

// writeAt 按绝对偏移输出数据；每 MiB 的前八字节为块序号，其余为偏移低八位，哈希可识别块顺序错误。
func writeAt(w http.ResponseWriter, offset int64, count int) (int, error) {
	within := int(offset % blockSize)
	written := 0
	if within < 8 {
		var header [8]byte
		binary.LittleEndian.PutUint64(header[:], uint64(offset/blockSize))
		n, err := w.Write(header[within:min(8, within+count)])
		written += n
		if err != nil {
			return written, err
		}
		within += n
	}
	if written < count {
		n, err := w.Write(pattern[within : within+count-written])
		return written + n, err
	}
	return written, nil
}

// serve 严格响应 Range，并只在大文件的第一条正文响应制造一次真实短读；重试仍保持同一 ETag。
func (s *source) serve(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodGet {
		w.WriteHeader(405)
		return
	}
	if r.URL.Path == "/stats" {
		s.mu.Lock()
		data := map[string]any{"active": s.active, "peak": s.peak, "requests": s.requests, "sent": s.sent, "dropped": s.dropped.Load()}
		s.mu.Unlock()
		_ = json.NewEncoder(w).Encode(data)
		return
	}
	size := largeSize
	if r.URL.Path == "/performance.bin" {
		size = 8 * 1024 * 1024 * 1024
	} else if r.URL.Path == "/small.bin" {
		size = blockSize
	} else if r.URL.Path != "/large.bin" {
		w.WriteHeader(404)
		return
	}
	var start, end int64
	if _, err := fmt.Sscanf(r.Header.Get("Range"), "bytes=%d-%d", &start, &end); err != nil || start < 0 || end < start || end >= size {
		w.WriteHeader(416)
		return
	}
	probe := start == 0 && end == 0
	fault := !probe && r.URL.Path == "/large.bin" && s.dropped.CompareAndSwap(false, true)
	limit := end - start + 1
	if fault {
		limit = min(limit, 8*1024*1024+137)
	}
	w.Header().Set("Content-Length", strconv.FormatInt(end-start+1, 10))
	w.Header().Set("Content-Range", fmt.Sprintf("bytes %d-%d/%d", start, end, size))
	w.Header().Set("ETag", `"acceptance-indexed-v1"`)
	w.WriteHeader(206)
	began := time.Now()
	sent := int64(0)
	reason := "complete"
	if !probe {
		s.mu.Lock()
		s.active++
		s.requests++
		s.peak = max(s.peak, s.active)
		s.mu.Unlock()
	}
	defer func() {
		s.mu.Lock()
		defer s.mu.Unlock()
		if !probe {
			s.active--
		}
		record := map[string]any{"file": strings.TrimPrefix(r.URL.Path, "/"), "start": start, "end": end, "sent": sent, "probe": probe, "fault": fault, "reason": reason, "startedUtc": began.UTC(), "endedUtc": time.Now().UTC()}
		file, err := os.OpenFile(filepath.Join(s.directory, "requests.jsonl"), os.O_CREATE|os.O_APPEND|os.O_WRONLY, 0600)
		if err == nil {
			_ = json.NewEncoder(file).Encode(record)
			_ = file.Close()
		}
	}()
	for sent < limit {
		count := int(min(limit-sent, blockSize-(start+sent)%blockSize))
		rate := int64(0)
		if !probe && r.URL.Path == "/performance.bin" {
			count = min(count, 16384)
			rate = 16384
		}
		if !probe && r.URL.Path == "/large.bin" && !s.fast.Load() {
			rate = 8 * 1024 * 1024
		}
		n, err := writeAt(w, start+sent, count)
		sent += int64(n)
		if !probe {
			s.mu.Lock()
			s.sent += int64(n)
			s.mu.Unlock()
		}
		if err != nil {
			reason = "disconnected"
			return
		}
		// 低速阶段用可取消等待，客户端暂停后不会遗留长睡眠连接。
		if rate > 0 {
			if flusher, ok := w.(http.Flusher); ok {
				flusher.Flush()
			}
			select {
			case <-r.Context().Done():
				reason = "cancelled"
				return
			case <-time.After(time.Duration(int64(n) * int64(time.Second) / rate)):
			}
		}
	}
	if fault {
		reason = "injected-short-read"
		if hijacker, ok := w.(http.Hijacker); ok {
			conn, buffer, err := hijacker.Hijack()
			if err == nil {
				_ = buffer.Flush()
				_ = conn.Close()
			}
		}
	}
}

// sample 独立逐秒记录实际活动请求及累计发送字节；性能复算不能用界面并发设置代替源端事实。
func (s *source) sample() {
	file, err := os.Create(filepath.Join(s.directory, "source-samples.csv"))
	if err != nil {
		panic(err)
	}
	defer file.Close()
	w := csv.NewWriter(file)
	_ = w.Write([]string{"utc", "elapsed", "active", "sent", "delta"})
	w.Flush()
	began := time.Now()
	previous := int64(0)
	ticker := time.NewTicker(time.Second)
	defer ticker.Stop()
	for now := range ticker.C {
		s.mu.Lock()
		active, sent := s.active, s.sent
		s.mu.Unlock()
		_ = w.Write([]string{now.UTC().Format(time.RFC3339Nano), fmt.Sprint(time.Since(began).Seconds()), fmt.Sprint(active), fmt.Sprint(sent), fmt.Sprint(sent - previous)})
		w.Flush()
		previous = sent
		_, err := os.Stat(filepath.Join(s.directory, "fast.flag"))
		s.fast.Store(err == nil)
	}
}

// main 所有证据写入显式测试目录，服务地址和样本大小固定；端口被占用时直接失败而不连接其他服务。
func main() {
	directory := flag.String("directory", "", "证据目录")
	port := flag.Int("port", 18782, "回环端口")
	flag.Parse()
	if *directory == "" {
		panic("缺少测试目录")
	}
	if err := os.MkdirAll(*directory, 0700); err != nil {
		panic(err)
	}
	for i := range pattern {
		pattern[i] = byte(i)
	}
	s := &source{directory: *directory}
	go s.sample()
	ready, _ := json.Marshal(map[string]any{"pid": os.Getpid(), "port": *port, "largeSize": largeSize, "blockSize": blockSize, "pattern": "每MiB前8字节为块序号little-endian，其余为绝对偏移低8位"})
	if err := os.WriteFile(filepath.Join(*directory, "ready.json"), ready, 0600); err != nil {
		panic(err)
	}
	server := http.Server{Addr: fmt.Sprintf("127.0.0.1:%d", *port), Handler: http.HandlerFunc(s.serve), ReadHeaderTimeout: 10 * time.Second}
	if err := server.ListenAndServe(); err != nil {
		panic(err)
	}
}
