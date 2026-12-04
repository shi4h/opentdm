package huggingface

import (
	"context"
	"errors"
	"fmt"
	"net/http"
	"net/url"
	"strconv"
	"strings"
	"sync"
	"time"

	"opentdm/internal/requestlimit"
)

type Session struct {
	client     *Client
	identity   Identity
	mu         sync.Mutex
	generation int
	refreshing chan struct{}
	refreshErr error
}

// Open 为每次任务调度创建来源会话，重试预算与失败缓存不跨手动继续共享，也不启动后台进程。
func (c *Client) Open(identity Identity) *Session { return &Session{client: c, identity: identity} }

// currentGeneration 只读取代际，所有网络工作都在锁外执行。
func (s *Session) currentGeneration() int { s.mu.Lock(); defer s.mu.Unlock(); return s.generation }

// refresh 对同一失效代际只重新校验一次身份；错误在本调度内共享，避免多个分块放大失败请求。
func (s *Session) refresh(ctx context.Context, previous int) error {
	for {
		s.mu.Lock()
		if s.refreshErr != nil || s.generation != previous {
			err := s.refreshErr
			s.mu.Unlock()
			return err
		}
		if s.generation >= 3 {
			s.mu.Unlock()
			return errors.New("HF 地址刷新达到本次调度上限，请稍后重试原任务")
		}
		if done := s.refreshing; done != nil {
			s.mu.Unlock()
			requestlimit.Waiting(ctx, "来源校验")
			select {
			case <-ctx.Done():
				requestlimit.Waiting(ctx, "")
				return ctx.Err()
			case <-done:
			}
			requestlimit.Waiting(ctx, "")
			continue
		}
		done := make(chan struct{})
		s.refreshing = done
		s.mu.Unlock()
		_, err := s.client.resolve(ctx, s.identity, true)
		s.mu.Lock()
		// 不把失败解析变成新代际，也不允许其他等待者在同一周期再次连续发起解析。
		if err == nil {
			s.generation++
		}
		s.refreshErr, s.refreshing = err, nil
		close(done)
		s.mu.Unlock()
		return err
	}
}

// expired 只识别明确的数值到期时间，未知签名和普通权限拒绝不能被猜成过期。
func expired(raw string) bool {
	u, err := url.Parse(raw)
	if err != nil {
		return false
	}
	value := u.Query().Get("Expires")
	seconds, err := strconv.ParseInt(value, 10, 64)
	return err == nil && seconds > 0 && time.Now().Unix() >= seconds
}

// checkOriginIdentity 在跳转前核对来源公开版本头；终端 CDN ETag 由传输引擎另行校验。
func (s *Session) checkOriginIdentity(resp *http.Response) error {
	if commit := resp.Header.Get("X-Repo-Commit"); commit != "" && commit != s.identity.Commit {
		return errors.New("HF 来源提交发生变化，已停止以保护原断点")
	}
	if oid := resp.Header.Get("X-Linked-Etag"); oid != "" && strings.Trim(oid, `"`) != s.identity.OID {
		return errors.New("HF 来源内容摘要发生变化，已停止以保护原断点")
	}
	if raw := resp.Header.Get("X-Linked-Size"); raw != "" {
		size, err := strconv.ParseInt(raw, 10, 64)
		if err != nil || size != s.identity.Size {
			return errors.New("HF 来源文件大小发生变化")
		}
	}
	return nil
}

// follow 每个实际 Range 都从固定来源取得适用地址，不复用探测请求的签名到另一个字节范围。
func (s *Session) follow(ctx context.Context, headers map[string]string, generation int) (*http.Response, error) {
	raw := s.identity.URL() + "?download=true"
	if generation > 0 {
		raw += "&opentdm_refresh=" + strconv.Itoa(generation) + "-" + fmt.Sprint(time.Now().UnixNano())
	}
	for hop := 0; hop < 10; hop++ {
		resp, err := s.client.request(ctx, raw, headers)
		if err != nil {
			return nil, err
		}
		u, _ := url.Parse(raw)
		if isHubOrigin(u) {
			if err := s.checkOriginIdentity(resp); err != nil {
				resp.Body.Close()
				return nil, err
			}
		}
		// 只处理 GET 安全跳转，限制跳数且不传播 Cookie；每一跳重新判断认证的精确 origin。
		if resp.StatusCode == 301 || resp.StatusCode == 302 || resp.StatusCode == 303 || resp.StatusCode == 307 || resp.StatusCode == 308 {
			location, err := resp.Location()
			resp.Body.Close()
			if err != nil || location.Scheme != "https" || location.User != nil {
				return nil, errors.New("HF 下载重定向无效或不安全")
			}
			raw = location.String()
			continue
		}
		return resp, nil
	}
	return nil, errors.New("HF 下载重定向次数过多")
}

// Request 只有已过期数据地址的 403 才触发一次协调刷新；新地址仍失败时返回外层有限重试策略。
func (s *Session) Request(ctx context.Context, headers map[string]string) (*http.Response, error) {
	if err := s.identity.Validate(); err != nil {
		return nil, err
	}
	// 已确认本调度无法刷新时直接共享失败，不能让外层重试再次请求同一个失效地址。
	s.mu.Lock()
	refreshErr := s.refreshErr
	s.mu.Unlock()
	if refreshErr != nil {
		return nil, refreshErr
	}
	generation := s.currentGeneration()
	resp, err := s.follow(ctx, headers, generation)
	if err != nil {
		return nil, err
	}
	// 响应 Request 由 HTTP 客户端提供，签名仅用于内存中的失效判别，从不写入任务记录。
	if resp.StatusCode == 403 && resp.Request != nil && !isHubOrigin(resp.Request.URL) && expired(resp.Request.URL.String()) {
		resp.Body.Close()
		if err := s.refresh(ctx, generation); err != nil {
			return nil, err
		}
		resp, err = s.follow(ctx, headers, s.currentGeneration())
		if err != nil {
			return nil, err
		}
	}
	if resp.StatusCode >= 400 {
		err := statusError(resp)
		resp.Body.Close()
		return nil, err
	}
	if encoding := resp.Header.Get("Content-Encoding"); encoding != "" && encoding != "identity" {
		resp.Body.Close()
		return nil, errors.New("HF 返回压缩响应，不能按文件字节校验")
	}
	return resp, nil
}
