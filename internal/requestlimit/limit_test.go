package requestlimit

import (
	"context"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"
)

// waitQueue 等待真实队列登记，不用固定睡眠猜测异步请求已到达。
func waitQueue(t *testing.T, l *Limiter, count int) {
	t.Helper()
	deadline := time.Now().Add(time.Second)
	for time.Now().Before(deadline) {
		l.mu.Lock()
		got := len(l.queue)
		l.mu.Unlock()
		if got == count {
			return
		}
		time.Sleep(time.Millisecond)
	}
	t.Fatal("额度等待未达到预期")
}

// TestFIFOAndHostIsolation 同主机按到达顺序运行，另一主机不会被饱和主机队头阻塞。
func TestFIFOAndHostIsolation(t *testing.T) {
	l := New(Config{Global: 2, PerHost: 1})
	first, err := l.acquire(context.Background(), "a.test")
	if err != nil {
		t.Fatal(err)
	}
	second := make(chan func(), 1)
	go func() {
		release, err := l.acquire(context.Background(), "a.test")
		if err == nil {
			second <- release
		}
	}()
	waitQueue(t, l, 1)
	other, err := l.acquire(context.Background(), "b.test")
	if err != nil {
		t.Fatal(err)
	}
	third := make(chan func(), 1)
	go func() {
		release, err := l.acquire(context.Background(), "a.test")
		if err == nil {
			third <- release
		}
	}()
	waitQueue(t, l, 2)
	first()
	select {
	case release := <-second:
		release()
	case <-time.After(time.Second):
		t.Fatal("较早请求被饿死")
	}
	select {
	case release := <-third:
		release()
	case <-time.After(time.Second):
		t.Fatal("后续请求没有推进")
	}
	other()
	l.mu.Lock()
	defer l.mu.Unlock()
	if l.active != 0 || len(l.queue) != 0 || len(l.hosts) != 0 {
		t.Fatal("释放后仍有额度或主机残留")
	}
}

// TestControlReserveAndCancellation 正文占满其份额后探测仍可进入；取消等待与释放竞争不泄漏额度。
func TestControlReserveAndCancellation(t *testing.T) {
	l := New(Config{Global: 3, PerHost: 3, ControlReserve: 1})
	one, _ := l.acquire(context.Background(), "same.test")
	two, _ := l.acquire(context.Background(), "same.test")
	ctx, cancel := context.WithCancel(context.Background())
	waiting := make(chan error, 1)
	go func() {
		release, err := l.acquire(ctx, "same.test")
		if release != nil {
			release()
		}
		waiting <- err
	}()
	waitQueue(t, l, 1)
	probe, err := l.acquire(Control(context.Background()), "same.test")
	if err != nil {
		t.Fatal(err)
	}
	cancel()
	one()
	select {
	case err := <-waiting:
		if !errors.Is(err, context.Canceled) {
			t.Fatal("等待取消未保留语义")
		}
	case <-time.After(time.Second):
		t.Fatal("取消没有结束")
	}
	probe()
	two()
	l.mu.Lock()
	defer l.mu.Unlock()
	if l.active != 0 || l.data != 0 || len(l.queue) != 0 || len(l.hosts) != 0 || len(l.dataHosts) != 0 {
		t.Fatal("取消泄漏额度")
	}
}

// TestBodyLeaseAndRedirect 额度持续到响应正文结束；关闭响应及跨地址跳转都能释放，不在响应头后提前放行。
func TestBodyLeaseAndRedirect(t *testing.T) {
	gate := make(chan struct{})
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path == "/redirect" {
			http.Redirect(w, r, "/body", 302)
			return
		}
		w.Header().Set("Content-Length", "2")
		w.WriteHeader(200)
		_, _ = w.Write([]byte("a"))
		w.(http.Flusher).Flush()
		select {
		case <-gate:
			_, _ = w.Write([]byte("b"))
		case <-r.Context().Done():
		}
	}))
	defer server.Close()
	l := New(Config{Global: 1, PerHost: 1})
	base := http.DefaultTransport.(*http.Transport).Clone()
	defer base.CloseIdleConnections()
	client := &http.Client{Transport: l.Wrap(base)}
	resp, err := client.Get(server.URL + "/redirect")
	if err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithCancel(context.Background())
	done := make(chan error, 1)
	go func() {
		req, _ := http.NewRequestWithContext(ctx, http.MethodGet, server.URL+"/body", nil)
		response, err := client.Do(req)
		if response != nil {
			response.Body.Close()
		}
		done <- err
	}()
	waitQueue(t, l, 1)
	cancel()
	select {
	case err := <-done:
		if !errors.Is(err, context.Canceled) {
			t.Fatal("等待响应未取消")
		}
	case <-time.After(time.Second):
		t.Fatal("等待卡住")
	}
	close(gate)
	data, err := io.ReadAll(resp.Body)
	resp.Body.Close()
	resp.Body.Close()
	if err != nil || string(data) != "ab" {
		t.Fatal("正文读取错误")
	}
	l.mu.Lock()
	defer l.mu.Unlock()
	if l.active != 0 {
		t.Fatal("EOF 或重复关闭没有正确归还额度")
	}
}

type failedTransport struct{}

// RoundTrip 模拟建立连接失败，验证错误路径不会消耗永久名额。
func (failedTransport) RoundTrip(*http.Request) (*http.Response, error) {
	return nil, errors.New("fixture failure")
}

// TestFailedTransportReleasesQuota 连续建立失败仍可重新发起请求，等待反馈也不会残留。
func TestFailedTransportReleasesQuota(t *testing.T) {
	l := New(Config{Global: 1, PerHost: 1})
	client := &http.Client{Transport: l.Wrap(failedTransport{})}
	for range 3 {
		if _, err := client.Get("http://fixture.test/file"); err == nil || !strings.Contains(err.Error(), "fixture failure") {
			t.Fatal("错误请求没有结束")
		}
	}
	l.mu.Lock()
	defer l.mu.Unlock()
	if l.active != 0 || len(l.queue) != 0 {
		t.Fatal("建立连接失败后额度残留")
	}
}
