package main

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"opentdm/internal/transfer"
)

// 以下适配器只存在于验证测试中；回环桥用于复用未增加源接口的正式引擎，不作为产品架构。
type resolvedFile struct {
	URL         string
	Commit      string
	ContentHash string
	Size        int64
	Expires     time.Time
	Generation  int
}

type candidateSource struct {
	mu         sync.Mutex
	current    resolvedFile
	resolving  chan struct{}
	refreshErr error
	resolve    func(context.Context) (resolvedFile, error)
	client     *http.Client
}

// snapshot 返回当前地址代际的值拷贝，传输请求不在来源锁内等待网络。
func (s *candidateSource) snapshot() resolvedFile {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.current
}

// refresh 合并同一代际的失败刷新，并缓存本恢复周期的错误；等待者取消不会发出额外请求。
func (s *candidateSource) refresh(ctx context.Context, generation int) (resolvedFile, error) {
	for {
		s.mu.Lock()
		if s.current.Generation != generation || s.refreshErr != nil {
			current, err := s.current, s.refreshErr
			s.mu.Unlock()
			return current, err
		}
		// 只在决定谁负责刷新时持锁，其他工作线程等待可取消的完成通知。
		if pending := s.resolving; pending != nil {
			s.mu.Unlock()
			select {
			case <-ctx.Done():
				return resolvedFile{}, ctx.Err()
			case <-pending:
			}
			continue
		}
		done := make(chan struct{})
		s.resolving = done
		s.mu.Unlock()
		candidate, err := s.resolve(ctx)
		s.mu.Lock()
		// 内容身份与传输校验器分离；同一个临时地址返回另一资源也不能跨版本拼接。
		if err == nil && (candidate.Commit != s.current.Commit || candidate.ContentHash != s.current.ContentHash || candidate.Size != s.current.Size) {
			err = errors.New("来源版本变化")
		}
		if err == nil {
			candidate.Generation = generation + 1
			s.current = candidate
		}
		s.refreshErr, s.resolving = err, nil
		close(done)
		current := s.current
		s.mu.Unlock()
		return current, err
	}
}

// fetch 对数据端只发送 Range 和 If-Range，模型账户凭据仅由来源解析端持有。
func (s *candidateSource) fetch(ctx context.Context, file resolvedFile, headers http.Header) (*http.Response, error) {
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, file.URL, nil)
	if err != nil {
		return nil, err
	}
	req.Header.Set("Range", headers.Get("Range"))
	req.Header.Set("If-Range", headers.Get("If-Range"))
	req.Header.Set("Accept-Encoding", "identity")
	return s.client.Do(req)
}

// open 仅在可确认已过期的旧地址遭拒时尝试一次协调刷新，普通 403 不放大为认证重试风暴。
func (s *candidateSource) open(ctx context.Context, headers http.Header) (*http.Response, error) {
	file := s.snapshot()
	resp, err := s.fetch(ctx, file, headers)
	if err != nil || resp.StatusCode != 403 || file.Expires.IsZero() || time.Now().Before(file.Expires) {
		return resp, err
	}
	resp.Body.Close()
	file, err = s.refresh(ctx, file.Generation)
	if err != nil {
		return nil, err
	}
	// 本次请求最多使用一个新地址；新地址仍失败时交给上层有限预算，不递归刷新。
	return s.fetch(ctx, file, headers)
}

// noRedirectClient 保证源解析不会将账户认证自动跟随到另一个主机，外部跳转需单独验证。
func noRedirectClient() *http.Client {
	return &http.Client{Timeout: 3 * time.Second, CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }}
}

// issuerResolver 用假账户凭据模拟有权限的官方解析端；响应只在内存中使用，不打印签名地址。
func issuerResolver(raw string) func(context.Context) (resolvedFile, error) {
	return func(ctx context.Context) (resolvedFile, error) {
		req, err := http.NewRequestWithContext(ctx, http.MethodGet, raw, nil)
		if err != nil {
			return resolvedFile{}, err
		}
		req.Header.Set("Authorization", "Bearer fixture-read-token")
		resp, err := noRedirectClient().Do(req)
		if err != nil {
			return resolvedFile{}, err
		}
		defer resp.Body.Close()
		if resp.StatusCode != 200 {
			return resolvedFile{}, fmt.Errorf("来源解析 HTTP %d", resp.StatusCode)
		}
		var result resolvedFile
		err = json.NewDecoder(io.LimitReader(resp.Body, 32768)).Decode(&result)
		return result, err
	}
}

// bridge 仅为验证把候选来源接到现有下载引擎，生产实现应使用内部源接口而非启动本机代理。
func bridge(t *testing.T, source *candidateSource) *httptest.Server {
	t.Helper()
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodGet {
			t.Error("非 GET 请求")
			w.WriteHeader(405)
			return
		}
		resp, err := source.open(r.Context(), r.Header)
		if err != nil {
			w.WriteHeader(409)
			return
		}
		defer resp.Body.Close()
		// 只转交传输校验所需头，不把认证头或临时签名链接返回给正式引擎。
		for _, key := range []string{"Content-Range", "Content-Length", "ETag"} {
			if value := resp.Header.Get(key); value != "" {
				w.Header().Set(key, value)
			}
		}
		w.WriteHeader(resp.StatusCode)
		_, _ = io.Copy(w, resp.Body)
	}))
	t.Cleanup(server.Close)
	return server
}

// TestRefreshPreservesEnginePrefixes 八路旧地址同时过期只刷新一次，正式引擎保留原偏移并完成真实文件。
func TestRefreshPreservesEnginePrefixes(t *testing.T) {
	payload := bytes.Repeat([]byte("same-content-0123456789"), 1024)
	var oldRequests, dataRequests, resolutions, leaked atomic.Int32
	allExpired := make(chan struct{})
	var requestsMu sync.Mutex
	var starts []int64
	data := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodGet {
			t.Error("非 GET 数据请求")
		}
		if r.Header.Get("Authorization") != "" {
			leaked.Add(1)
		}
		if r.URL.Path == "/old" {
			// 让第一轮八路都看见相同过期代际，避免只测到串行刷新后复用。
			if oldRequests.Add(1) == 8 {
				close(allExpired)
			}
			select {
			case <-allExpired:
			case <-r.Context().Done():
				return
			}
			w.WriteHeader(403)
			return
		}
		dataRequests.Add(1)
		var start, end int64
		fmt.Sscanf(r.Header.Get("Range"), "bytes=%d-%d", &start, &end)
		requestsMu.Lock()
		starts = append(starts, start)
		requestsMu.Unlock()
		w.Header().Set("Content-Range", fmt.Sprintf("bytes %d-%d/%d", start, end, len(payload)))
		w.Header().Set("Content-Length", fmt.Sprint(end-start+1))
		w.Header().Set("ETag", `"transport-v1"`)
		w.WriteHeader(206)
		_, _ = w.Write(payload[start : end+1])
	}))
	defer data.Close()
	identity := resolvedFile{Commit: "fixed-commit", ContentHash: "content-sha", Size: int64(len(payload))}
	issuer := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		resolutions.Add(1)
		if r.Method != http.MethodGet || r.Header.Get("Authorization") != "Bearer fixture-read-token" {
			t.Error("解析端认证或方法错误")
		}
		fresh := identity
		fresh.URL, fresh.Expires = data.URL+"/fresh?signature=fixture-new", time.Now().Add(time.Hour)
		_ = json.NewEncoder(w).Encode(fresh)
	}))
	defer issuer.Close()
	old := identity
	old.URL, old.Expires = data.URL+"/old?signature=fixture-old", time.Now().Add(-time.Minute)
	source := &candidateSource{current: old, resolve: issuerResolver(issuer.URL), client: noRedirectClient()}
	endpoint := bridge(t, source)
	directory := t.TempDir()
	meta := transfer.Metadata{Filename: "result.bin", Size: int64(len(payload)), Ranges: true, Validator: `"transport-v1"`}
	chunks := transfer.NewProgress(meta).Snapshot()
	chunks[0].Downloaded = 4
	chunkDirectory := filepath.Join(directory, "chunks")
	if err := os.MkdirAll(chunkDirectory, 0700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(chunkDirectory, "0.part"), payload[:4], 0600); err != nil {
		t.Fatal(err)
	}
	// 通过实际恢复核对和正式引擎下载，而不是只断言候选适配器内部状态。
	progress, _, err := transfer.Reconcile(chunkDirectory, chunks)
	if err != nil {
		t.Fatal(err)
	}
	engine := transfer.New()
	defer engine.Close()
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	job := transfer.Job{ID: "source-contract", URL: endpoint.URL, Directory: directory, Filename: "result.bin", ChunkDirectory: chunkDirectory, Meta: meta, Progress: progress}
	if err := engine.Run(ctx, job); err != nil {
		t.Fatal(err)
	}
	actual, err := os.ReadFile(filepath.Join(directory, "result.bin"))
	if err != nil || sha256.Sum256(actual) != sha256.Sum256(payload) {
		t.Fatal("刷新后文件内容错误")
	}
	if resolutions.Load() != 1 || oldRequests.Load() != 8 || dataRequests.Load() != 32 || leaked.Load() != 0 {
		t.Fatalf("刷新/请求/凭据边界错误：解析=%d 旧=%d 数据=%d 泄露=%d", resolutions.Load(), oldRequests.Load(), dataRequests.Load(), leaked.Load())
	}
	for _, start := range starts {
		if start == 0 {
			t.Fatal("有效断点被从零重下")
		}
	}
	// 最终文件已存在时仍由正式发布逻辑拒绝覆盖；完整块再次合并也不发额外网络请求。
	if err := engine.Run(ctx, job); err == nil {
		t.Fatal("覆盖了已有目标")
	}
	if dataRequests.Load() != 32 {
		t.Fatal("完整分块重复请求")
	}
	t.Log("8 路过期 / 1 次解析 / 32 个有效区间；原前缀保留，内容哈希一致，目标冲突不覆盖")
}

// TestRefreshRejectsChangedOrDeniedSource 并发刷新失败在本周期共享，版本变化与权限撤销不能触发多次解析。
func TestRefreshRejectsChangedOrDeniedSource(t *testing.T) {
	for _, denied := range []bool{false, true} {
		t.Run(fmt.Sprint(denied), func(t *testing.T) {
			var resolutions atomic.Int32
			issuer := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				resolutions.Add(1)
				if denied {
					w.WriteHeader(403)
					return
				}
				_ = json.NewEncoder(w).Encode(resolvedFile{Commit: "changed", ContentHash: "other", Size: 128})
			}))
			defer issuer.Close()
			source := &candidateSource{current: resolvedFile{Commit: "original", ContentHash: "sha", Size: 128}, resolve: issuerResolver(issuer.URL)}
			var workers sync.WaitGroup
			for range 8 {
				workers.Go(func() {
					if _, err := source.refresh(context.Background(), 0); err == nil {
						t.Error("接受了变化或无权来源")
					}
				})
			}
			workers.Wait()
			if resolutions.Load() != 1 || source.snapshot().Commit != "original" {
				t.Fatal("失败刷新放大请求或改变原内容身份")
			}
		})
	}
}

// TestFreshForbiddenDoesNotRefresh 普通未过期的 403 原样反馈，不能把权限拒绝当成签名失效。
func TestFreshForbiddenDoesNotRefresh(t *testing.T) {
	data := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { w.WriteHeader(403) }))
	defer data.Close()
	var refreshed atomic.Int32
	source := &candidateSource{current: resolvedFile{URL: data.URL, Expires: time.Now().Add(time.Hour)}, client: noRedirectClient(), resolve: func(context.Context) (resolvedFile, error) {
		refreshed.Add(1)
		return resolvedFile{}, errors.New("不应刷新")
	}}
	resp, err := source.open(context.Background(), http.Header{})
	if err != nil {
		t.Fatal(err)
	}
	defer resp.Body.Close()
	if resp.StatusCode != 403 || refreshed.Load() != 0 {
		t.Fatal("普通 403 被放大重试")
	}
}

// TestRefreshCancellationAndCredentialRedirect 验证刷新和等待都响应取消，解析端跳转不会携带账户凭据离开。
func TestRefreshCancellationAndCredentialRedirect(t *testing.T) {
	entered := make(chan struct{})
	issuer := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { close(entered); <-r.Context().Done() }))
	source := &candidateSource{resolve: issuerResolver(issuer.URL)}
	ctx, cancel := context.WithCancel(context.Background())
	finished := make(chan error, 2)
	go func() { _, err := source.refresh(ctx, 0); finished <- err }()
	<-entered
	go func() { _, err := source.refresh(ctx, 0); finished <- err }()
	cancel()
	for range 2 {
		select {
		case err := <-finished:
			if err == nil {
				t.Fatal("取消未返回错误")
			}
		case <-time.After(time.Second):
			t.Fatal("刷新取消未结束")
		}
	}
	issuer.Close()
	// 仅允许观察解析端的响应；不依赖 HTTP 客户端默认的跨域凭据转发细节。
	var foreignRequests atomic.Int32
	foreign := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { foreignRequests.Add(1) }))
	defer foreign.Close()
	redirect := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { http.Redirect(w, r, foreign.URL, 302) }))
	defer redirect.Close()
	if _, err := issuerResolver(redirect.URL)(context.Background()); err == nil || foreignRequests.Load() != 0 {
		t.Fatal("解析认证跟随了外部跳转")
	}
}

// TestCallerConcurrencyMapping 用真实服务端活动数验证候选来源不会暗中增加正文下载工作线程。
func TestCallerConcurrencyMapping(t *testing.T) {
	for _, limit := range []int{1, 8, 16, 32} {
		t.Run(fmt.Sprint(limit), func(t *testing.T) {
			var active, peak, requests atomic.Int32
			firstWave := make(chan struct{})
			data := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				if r.Method != http.MethodGet || r.Header.Get("Authorization") != "" {
					t.Error("正文请求方法或凭据边界错误")
				}
				current := active.Add(1)
				defer active.Add(-1)
				for old := peak.Load(); current > old && !peak.CompareAndSwap(old, current); old = peak.Load() {
				}
				if requests.Add(1) == int32(limit) {
					close(firstWave)
				}
				select {
				case <-firstWave:
				case <-r.Context().Done():
					return
				}
				w.Header().Set("Content-Length", "1")
				_, _ = w.Write([]byte("a"))
			}))
			defer data.Close()
			source := &candidateSource{current: resolvedFile{URL: data.URL, Expires: time.Now().Add(time.Hour)}, client: noRedirectClient()}
			var workers sync.WaitGroup
			// 每个调用者等响应结束后才领取下一次请求，调度上限与连接池不能混称。
			for range limit {
				workers.Go(func() {
					for range 2 {
						resp, err := source.open(context.Background(), http.Header{})
						if err != nil {
							t.Error(err)
							return
						}
						_, err = io.Copy(io.Discard, resp.Body)
						resp.Body.Close()
						if err != nil {
							t.Error(err)
							return
						}
					}
				})
			}
			workers.Wait()
			if peak.Load() != int32(limit) || requests.Load() != int32(limit*2) || active.Load() != 0 {
				t.Fatalf("实际活动=%d，请求=%d，残留=%d", peak.Load(), requests.Load(), active.Load())
			}
			t.Logf("调用者上限=%d，服务端正文活动峰值=%d，请求=%d", limit, peak.Load(), requests.Load())
		})
	}
}
