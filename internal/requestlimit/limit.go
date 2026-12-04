// Package requestlimit 对应用 HTTP 请求统一限额，额度覆盖请求建立到响应读取结束，而非只限制空闲连接。
package requestlimit

import (
	"context"
	"errors"
	"io"
	"net/http"
	"strings"
	"sync"
)

// DefaultConfig 让一个任务可使用三十二路正文，同时为探测与刷新保留四个位置，防止控制请求被大文件堵住。
var DefaultConfig = Config{Global: 64, PerHost: 36, ControlReserve: 4}

type Config struct{ Global, PerHost, ControlReserve int }
type waiter struct {
	host    string
	control bool
	ready   chan struct{}
	granted bool
}
type Limiter struct {
	mu               sync.Mutex
	config           Config
	active, data     int
	hosts, dataHosts map[string]int
	queue            []*waiter
}
type contextKey uint8

const (
	controlKey contextKey = iota
	observerKey
)

// Control 标记探测或来源校验；控制请求仍占总额度，仅可使用正文不能占满的预留位置。
func Control(ctx context.Context) context.Context { return context.WithValue(ctx, controlKey, true) }

// Observe 安装当前分块的等待反馈，不修改任务状态或传输计数。
func Observe(ctx context.Context, observer func(string)) context.Context {
	return context.WithValue(ctx, observerKey, observer)
}

// Waiting 通知实际等待原因，空值表示结束；回调只在额度锁之外执行，避免与进度锁形成环。
func Waiting(ctx context.Context, reason string) {
	if observer, ok := ctx.Value(observerKey).(func(string)); ok {
		observer(reason)
	}
}

// New 接受内部确定的额度，非法配置属于程序错误；用户可调的仅是任务并发数。
func New(config Config) *Limiter {
	if config.Global < 1 || config.PerHost < 1 || config.ControlReserve < 0 || config.ControlReserve >= min(config.Global, config.PerHost) {
		panic("HTTP 额度配置无效")
	}
	return &Limiter{config: config, hosts: make(map[string]int), dataHosts: make(map[string]int)}
}

// dispatch 按到达顺序服务可运行请求，跳过已饱和主机，避免其阻塞其他主机；不抢占正在传输的响应。
func (l *Limiter) dispatch() {
	remaining := l.queue[:0]
	for _, request := range l.queue {
		allowed := l.active < l.config.Global && l.hosts[request.host] < l.config.PerHost
		if !request.control {
			allowed = allowed && l.data < l.config.Global-l.config.ControlReserve && l.dataHosts[request.host] < l.config.PerHost-l.config.ControlReserve
		}
		if !allowed {
			remaining = append(remaining, request)
			continue
		}
		// 分配与计数在同一锁下完成；被唤醒的调用者即使同时取消也必须归还额度。
		l.active++
		l.hosts[request.host]++
		if !request.control {
			l.data++
			l.dataHosts[request.host]++
		}
		request.granted = true
		close(request.ready)
	}
	clear(l.queue[len(remaining):])
	l.queue = remaining
}

// releaseLocked 只归还已经分配的请求，同时清理不再使用的主机记录，避免长时间运行积累域名。
func (l *Limiter) releaseLocked(request *waiter) {
	l.active--
	l.hosts[request.host]--
	if l.hosts[request.host] == 0 {
		delete(l.hosts, request.host)
	}
	if !request.control {
		l.data--
		l.dataHosts[request.host]--
		if l.dataHosts[request.host] == 0 {
			delete(l.dataHosts, request.host)
		}
	}
}

// acquire 的等待可被暂停或退出取消；只短暂持额度锁，不持任务管理锁等待网络。
func (l *Limiter) acquire(ctx context.Context, host string) (func(), error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	control, _ := ctx.Value(controlKey).(bool)
	request := &waiter{host: strings.TrimSuffix(strings.ToLower(host), "."), control: control, ready: make(chan struct{})}
	l.mu.Lock()
	l.queue = append(l.queue, request)
	l.dispatch()
	waiting := !request.granted
	l.mu.Unlock()
	if waiting {
		Waiting(ctx, "连接额度")
		defer Waiting(ctx, "")
	}
	select {
	case <-request.ready:
	case <-ctx.Done():
	}
	l.mu.Lock()
	if err := ctx.Err(); err != nil {
		// 取消与授予同时到达时按真实授予状态清理，不能泄漏一个永久占用的名额。
		if request.granted {
			l.releaseLocked(request)
		} else {
			for i, entry := range l.queue {
				if entry == request {
					copy(l.queue[i:], l.queue[i+1:])
					l.queue[len(l.queue)-1] = nil
					l.queue = l.queue[:len(l.queue)-1]
					break
				}
			}
		}
		l.dispatch()
		l.mu.Unlock()
		return nil, err
	}
	l.mu.Unlock()
	var once sync.Once
	return func() { once.Do(func() { l.mu.Lock(); l.releaseLocked(request); l.dispatch(); l.mu.Unlock() }) }, nil
}

type transport struct {
	base    http.RoundTripper
	limiter *Limiter
}
type body struct {
	io.ReadCloser
	release func()
}

// Wrap 让普通 HTTP、HF 元数据与所有重定向跳转共用同一额度对象，不引入第二套下载线程。
func (l *Limiter) Wrap(base http.RoundTripper) http.RoundTripper {
	if base == nil {
		base = http.DefaultTransport
	}
	return &transport{base: base, limiter: l}
}

// RoundTrip 按实际目标主机计数；不同端口不能绕过同一主机额度，失败和空响应立即释放。
func (t *transport) RoundTrip(request *http.Request) (*http.Response, error) {
	release, err := t.limiter.acquire(request.Context(), request.URL.Hostname())
	if err != nil {
		return nil, err
	}
	response, err := t.base.RoundTrip(request)
	if err != nil {
		if response != nil && response.Body != nil {
			_ = response.Body.Close()
		}
		release()
		return nil, err
	}
	if response == nil {
		release()
		return nil, errors.New("HTTP 传输没有返回响应")
	}
	if response.Body == nil {
		release()
	} else {
		response.Body = &body{ReadCloser: response.Body, release: release}
	}
	return response, nil
}

// CloseIdleConnections 转发连接池清理，管理器退出不能因限额包装丢失原有释放能力。
func (t *transport) CloseIdleConnections() {
	if closer, ok := t.base.(interface{ CloseIdleConnections() }); ok {
		closer.CloseIdleConnections()
	}
}

// Read 正文读到 EOF 后释放请求额度；提前断流仍由上层检测，Close 可重复调用而不重复释放。
func (b *body) Read(buffer []byte) (int, error) {
	n, err := b.ReadCloser.Read(buffer)
	if err == io.EOF {
		b.release()
	}
	return n, err
}

// Close 覆盖短读、范围错误、重定向和取消分支，确保响应未读完时同样归还额度。
func (b *body) Close() error { err := b.ReadCloser.Close(); b.release(); return err }
