package transfer

import (
	"context"
	"errors"
	"fmt"
	"io"
	"math/rand/v2"
	"mime"
	"net"
	"net/http"
	"net/url"
	"path"
	"strconv"
	"strings"
	"time"

	"opentdm/internal/requestlimit"
)

type Engine struct {
	client      *http.Client
	RetryDelay  time.Duration
	IdleTimeout time.Duration
}
type remoteError struct {
	status  int
	retryAt time.Time
}

// Error 仅提供状态码，避免网络错误把带凭据的 URL 暴露给界面和日志。
func (e remoteError) Error() string { return fmt.Sprintf("服务器返回 HTTP %d", e.status) }

// New 沿用 TDM 的连接和退避默认值；共享连接池只服务本应用 HTTP 下载。
func New() *Engine {
	return NewWithClient(NewHTTPClient())
}

// NewWithClient 允许管理器让普通下载与 HF 复用同一受限连接池，测试也可在此注入受控网络。
func NewWithClient(client *http.Client) *Engine {
	return &Engine{client: client, RetryDelay: 2 * time.Second, IdleTimeout: 30 * time.Second}
}

// NewHTTPClient 让普通下载与可信来源适配共用连接参数，各自持有连接池与重定向策略。
func NewHTTPClient() *http.Client {
	transport := &http.Transport{
		Proxy:               http.ProxyFromEnvironment,
		DialContext:         (&net.Dialer{Timeout: 30 * time.Second, KeepAlive: 30 * time.Second}).DialContext,
		TLSHandshakeTimeout: 10 * time.Second, ResponseHeaderTimeout: 30 * time.Second,
		IdleConnTimeout: 90 * time.Second, MaxIdleConns: 64, MaxIdleConnsPerHost: 32,
		DisableCompression: true,
	}
	return &http.Client{Transport: requestlimit.New(requestlimit.DefaultConfig).Wrap(transport)}
}

// HTTPError 保留状态与等待时间，供来源适配在不暴露远端正文的情况下参与同一重试预算。
func HTTPError(status int, headers http.Header) error {
	return remoteError{status: status, retryAt: parseRetryAfter(headers.Get("Retry-After"), time.Now())}
}

// Close 释放本应用连接池；只在所有工作线程退出后调用，不影响其他应用网络。
func (e *Engine) Close() { e.client.CloseIdleConnections() }

// ValidateURL 限定完整 HTTP/HTTPS 地址；不通过额外网络请求校验，避免表单反复探测。
func ValidateURL(raw string) error {
	u, err := url.Parse(raw)
	if err != nil || u.Hostname() == "" || (u.Scheme != "http" && u.Scheme != "https") {
		return errors.New("请输入完整的 HTTP 或 HTTPS 下载链接")
	}
	return nil
}

// request 统一使用 GET 和 identity 编码，确保响应字节偏移对应最终文件而非压缩流。
func (e *Engine) request(ctx context.Context, raw string, headers map[string]string) (*http.Response, error) {
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, raw, nil)
	if err != nil {
		return nil, errors.New("无法创建下载请求")
	}
	req.Header.Set("User-Agent", "OpenTDM/0.1")
	req.Header.Set("Accept-Encoding", "identity")
	for key, value := range headers {
		req.Header.Set(key, value)
	}
	// net/url.Error 包含原始链接，剥离后仍保留可供重试判断的底层网络错误。
	resp, err := e.client.Do(req)
	if err != nil {
		var wrapped *url.Error
		if errors.As(err, &wrapped) {
			err = wrapped.Err
		}
		return nil, err
	}
	if resp.StatusCode >= 400 {
		resp.Body.Close()
		return nil, HTTPError(resp.StatusCode, resp.Header)
	}
	if encoding := resp.Header.Get("Content-Encoding"); encoding != "" && encoding != "identity" {
		resp.Body.Close()
		return nil, AtStage("校验响应", errors.New("服务器返回了无法按字节校验的压缩响应"))
	}
	return resp, nil
}

// contentRange 严格解析一个闭区间；拒绝通配总长、额外字符和越界，不能靠 206 状态判定续传安全。
func contentRange(value string) (start, end, total int64, err error) {
	invalid := errors.New("服务器 Content-Range 无效，已停止以避免文件损坏")
	if !strings.HasPrefix(value, "bytes ") {
		return 0, 0, 0, invalid
	}
	parts := strings.Split(strings.TrimPrefix(value, "bytes "), "/")
	if len(parts) != 2 {
		return 0, 0, 0, invalid
	}
	bounds := strings.Split(parts[0], "-")
	if len(bounds) != 2 {
		return 0, 0, 0, invalid
	}
	// 每段必须是十进制非负整数，且结束位置小于整个资源的长度。
	start, err = strconv.ParseInt(bounds[0], 10, 64)
	if err != nil {
		return 0, 0, 0, invalid
	}
	end, err = strconv.ParseInt(bounds[1], 10, 64)
	if err != nil {
		return 0, 0, 0, invalid
	}
	total, err = strconv.ParseInt(parts[1], 10, 64)
	if err != nil || start < 0 || end < start || total <= end {
		return 0, 0, 0, invalid
	}
	return start, end, total, nil
}

// Probe 用一个字节的 GET 同时确认大小与续传能力；不支持 Range 的 200 响应只读响应头。
func (e *Engine) Probe(ctx context.Context, raw string) (Metadata, error) {
	return e.probe(ctx, func(ctx context.Context) (*http.Response, error) {
		return e.request(ctx, raw, map[string]string{"Range": "bytes=0-0"})
	})
}

// ProbeSource 从同一探测校验入口读取特定来源，避免新增来源绕过实际 Range 与长度检查。
func (e *Engine) ProbeSource(ctx context.Context, source Requester) (Metadata, error) {
	return e.probe(ctx, func(ctx context.Context) (*http.Response, error) {
		return source.Request(ctx, map[string]string{"Range": "bytes=0-0"})
	})
}

// probe 负责正文与大小事实，来源身份解析由适配器完成；所有来源只读一个字节探测。
func (e *Engine) probe(ctx context.Context, request func(context.Context) (*http.Response, error)) (Metadata, error) {
	ctx = requestlimit.Control(ctx)
	ctx, cancel := context.WithTimeout(ctx, 30*time.Second)
	defer cancel()
	resp, err := request(ctx)
	if err != nil {
		return Metadata{}, err
	}
	defer resp.Body.Close()
	meta := Metadata{Size: resp.ContentLength, Filename: "download.bin"}
	// 重定向后的响应仍重新校验区间和长度，不能信任 Accept-Ranges 声明。
	switch resp.StatusCode {
	case http.StatusPartialContent:
		start, end, total, err := contentRange(resp.Header.Get("Content-Range"))
		if err != nil || start != 0 || end != 0 || (resp.ContentLength != -1 && resp.ContentLength != 1) {
			return Metadata{}, errors.New("下载源的 Range 探测响应不匹配")
		}
		if _, err := io.CopyN(io.Discard, resp.Body, 1); err != nil {
			return Metadata{}, errors.New("探测响应提前结束")
		}
		meta.Size, meta.Ranges = total, true
	case http.StatusOK:
	default:
		return Metadata{}, fmt.Errorf("不支持的下载响应 HTTP %d", resp.StatusCode)
	}
	if meta.Size <= 0 {
		return Metadata{}, errors.New("无法确认有效文件大小，暂不支持此下载源")
	}
	// 强 ETag 或修改时间可用于 If-Range；源发生变化时宁可失败，也不拼接不同版本。
	meta.Validator = resp.Header.Get("ETag")
	if meta.Validator == "" || strings.HasPrefix(meta.Validator, "W/") {
		meta.Validator = resp.Header.Get("Last-Modified")
	}
	// 持久化新完整响应策略的来源标记；历史无标记分块不能仅凭长度被信任。
	meta.FullResponse = !meta.CanResume()
	if filename := path.Base(resp.Request.URL.Path); filename != "." && filename != "/" && filename != "" {
		meta.Filename = filename
	}
	if _, params, err := mime.ParseMediaType(resp.Header.Get("Content-Disposition")); err == nil && params["filename"] != "" {
		meta.Filename = params["filename"]
	}
	return meta, nil
}

// retryable 保留原修复的读流断开与提前 EOF 重试分类；磁盘错误和错误区间不重试。
func retryable(err error) bool {
	if errors.Is(err, context.Canceled) || errors.Is(err, ErrCheckpoint) {
		return false
	}
	var remote remoteError
	if errors.As(err, &remote) {
		return remote.status == 429 || remote.status >= 500
	}
	var network net.Error
	return errors.As(err, &network) || errors.Is(err, io.ErrUnexpectedEOF) || errors.Is(err, context.DeadlineExceeded)
}

// backoff 沿用指数退避、两分钟上限和正负 10% 抖动，避免临时故障时密集重连。
func backoff(attempt int, base time.Duration) time.Duration {
	delay := min(base*time.Duration(1<<uint(attempt)), 2*time.Minute)
	return max(time.Duration(float64(delay)*(0.9+rand.Float64()*0.2)), time.Millisecond)
}
