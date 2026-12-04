package requestlimit

import (
	"context"
	"errors"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"net/url"
	"strings"
	"sync"
	"testing"
	"time"
)

// TestDefaultSharedBudget 用三个主机各三十二个请求证明全局正文限额与四个控制预留真实生效。
func TestDefaultSharedBudget(t *testing.T) {
	dataGate, controlGate := make(chan struct{}), make(chan struct{})
	dataReady, controlReady := make(chan struct{}), make(chan struct{})
	var mu sync.Mutex
	active, data, controls, peak := 0, 0, 0, 0
	hosts := map[string]int{}
	hostPeaks := map[string]int{}
	dataSignaled, controlSignaled := false, false
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		parsed, _ := url.Parse("http://" + r.Host)
		host := strings.TrimSuffix(strings.ToLower(parsed.Hostname()), ".")
		control := r.URL.Path == "/control"
		mu.Lock()
		active++
		hosts[host]++
		peak = max(peak, active)
		hostPeaks[host] = max(hostPeaks[host], hosts[host])
		if control {
			controls++
		} else {
			data++
		}
		if data == 60 && !dataSignaled {
			dataSignaled = true
			close(dataReady)
		}
		if controls == 4 && !controlSignaled {
			controlSignaled = true
			close(controlReady)
		}
		mu.Unlock()
		defer func() { mu.Lock(); active--; hosts[host]--; mu.Unlock() }()
		// 响应头与正文都由闸门控制，统计的是实际到达服务端的重叠请求。
		gate := dataGate
		if control {
			gate = controlGate
		}
		select {
		case <-gate:
		case <-r.Context().Done():
			return
		}
		w.Header().Set("Content-Length", "1")
		_, _ = w.Write([]byte("x"))
	}))
	defer server.Close()
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	base := http.DefaultTransport.(*http.Transport).Clone()
	base.Proxy = nil
	base.DialContext = func(ctx context.Context, _, _ string) (net.Conn, error) {
		return (&net.Dialer{}).DialContext(ctx, "tcp", server.Listener.Addr().String())
	}
	defer base.CloseIdleConnections()
	client := &http.Client{Transport: New(DefaultConfig).Wrap(base)}
	results := make(chan error, 100)
	request := func(ctx context.Context, raw string) {
		req, _ := http.NewRequestWithContext(ctx, http.MethodGet, raw, nil)
		resp, err := client.Do(req)
		if resp != nil {
			_, readErr := io.Copy(io.Discard, resp.Body)
			resp.Body.Close()
			if err == nil {
				err = readErr
			}
		}
		results <- err
	}
	for _, host := range []string{"a.test:9001", "b.test:9002", "c.test:9003"} {
		for range 32 {
			go request(ctx, "http://"+host+"/data")
		}
	}
	select {
	case <-dataReady:
	case <-ctx.Done():
		t.Fatal("正文没有达到六十路测试条件")
	}
	for range 4 {
		go request(Control(ctx), "http://A.TEST.:9009/control")
	}
	select {
	case <-controlReady:
	case <-ctx.Done():
		t.Fatal("正文占满后控制请求不能进入")
	}
	// 第五个控制请求必须等待，而不是突破总额度；取消不能占据永久位置。
	waitCtx, stop := context.WithTimeout(Control(ctx), 25*time.Millisecond)
	req, _ := http.NewRequestWithContext(waitCtx, http.MethodGet, "http://a.test:9010/control", nil)
	resp, err := client.Do(req)
	stop()
	if resp != nil {
		resp.Body.Close()
	}
	if !errors.Is(err, context.DeadlineExceeded) {
		t.Fatalf("总限额被突破：%v", err)
	}
	close(controlGate)
	close(dataGate)
	for range 100 {
		if err := <-results; err != nil {
			t.Fatal(err)
		}
	}
	mu.Lock()
	defer mu.Unlock()
	if peak != 64 || data != 96 || controls != 4 || active != 0 {
		t.Fatalf("共享预算错误：峰值=%d 正文=%d 控制=%d 残留=%d", peak, data, controls, active)
	}
	for _, value := range hostPeaks {
		if value > 36 {
			t.Fatal("主机名大小写或端口绕过限额")
		}
	}
	t.Logf("真实 HTTP 峰值=%d，正文请求=%d，控制请求=%d，主机峰值=%v", peak, data, controls, hostPeaks)
}
