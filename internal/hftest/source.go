// Package hftest 提供仅由测试引用的 HF 协议源，不监听公网或读取真实凭据。
package hftest

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"net/url"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"
)

const Token = "hf_fixtureReadToken123456789"
const Commit = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
const Link = "https://huggingface.co/owner/model/blob/main/weights.bin"

type Request struct {
	Host, Range, Path string
	Authorized        bool
}
type Fixture struct {
	Payload                                                                                                        []byte
	Hash                                                                                                           string
	RequireToken                                                                                                   bool
	Expire, Denied, DenyRefresh, Changed, BranchMoved, HoldBody, HoldRefresh, Forbidden, Corrupt, ValidatorChanged atomic.Bool
	API, ExpiredRequests, Leaked                                                                                   atomic.Int32
	RefreshEntered                                                                                                 chan struct{}
	refreshOnce                                                                                                    sync.Once
	expiredWave                                                                                                    chan struct{}
	mu                                                                                                             sync.Mutex
	requests                                                                                                       []Request
	server                                                                                                         *httptest.Server
	t                                                                                                              *testing.T
}

// New 创建独立可控来源；实际 HTTP 仅走回环，保留逻辑 HTTPS origin 供生产适配器验证认证边界。
func New(t *testing.T, requireToken bool) *Fixture {
	t.Helper()
	payload := bytes.Repeat([]byte("HF-fixed-content-0123456789"), 2048)
	digest := sha256.Sum256(payload)
	f := &Fixture{Payload: payload, Hash: hex.EncodeToString(digest[:]), RequireToken: requireToken, RefreshEntered: make(chan struct{}), expiredWave: make(chan struct{}), t: t}
	f.server = httptest.NewServer(http.HandlerFunc(f.serve))
	t.Cleanup(f.server.Close)
	return f
}

type routedTransport struct {
	base   http.RoundTripper
	target *url.URL
}

// RoundTrip 只替换网络目的地，响应仍保留原始逻辑 URL，避免测试绕过实际签名与 origin 判断。
func (r routedTransport) RoundTrip(request *http.Request) (*http.Response, error) {
	copyRequest := request.Clone(request.Context())
	copyURL := *request.URL
	copyRequest.Host = request.URL.Host
	copyURL.Scheme, copyURL.Host = r.target.Scheme, r.target.Host
	copyRequest.URL = &copyURL
	resp, err := r.base.RoundTrip(copyRequest)
	if resp != nil {
		resp.Request = request
	}
	return resp, err
}

// Client 返回测试专用 HTTP 依赖，不修改全局 Transport，也不会发出实际 HF 请求。
func (f *Fixture) Client() *http.Client {
	u, _ := url.Parse(f.server.URL)
	transport := http.DefaultTransport.(*http.Transport).Clone()
	transport.Proxy = nil
	f.t.Cleanup(transport.CloseIdleConnections)
	return &http.Client{Transport: routedTransport{base: transport, target: u}}
}

// Requests 返回请求事实副本，供暂停和凭据测试核对而不读取任何原始 Token。
func (f *Fixture) Requests() []Request {
	f.mu.Lock()
	defer f.mu.Unlock()
	return append([]Request(nil), f.requests...)
}

// serve 区分可信解析端和数据端，严格验证方法、认证及每个签名所允许的 Range。
func (f *Fixture) serve(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodGet {
		f.t.Error("出现非 GET 请求")
		w.WriteHeader(405)
		return
	}
	auth := r.Header.Get("Authorization")
	f.mu.Lock()
	f.requests = append(f.requests, Request{Host: r.Host, Range: r.Header.Get("Range"), Path: r.URL.Path, Authorized: auth != ""})
	f.mu.Unlock()
	if r.Host == "huggingface.co" {
		if f.RequireToken && auth != "Bearer "+Token {
			w.WriteHeader(401)
			return
		}
		if f.Denied.Load() {
			w.Header().Set("X-Error-Code", "GatedRepo")
			w.WriteHeader(403)
			return
		}
		if strings.HasPrefix(r.URL.Path, "/api/models/") {
			f.metadata(w, r)
			return
		}
		f.redirect(w, r)
		return
	}
	if auth != "" || r.Header.Get("Cookie") != "" {
		f.Leaked.Add(1)
	}
	f.body(w, r)
}

// metadata 模拟固定 commit 与分支变化；刷新可停在响应前，验证取消不留下后台等待。
func (f *Fixture) metadata(w http.ResponseWriter, r *http.Request) {
	f.API.Add(1)
	if f.DenyRefresh.Load() && r.URL.Query().Get("opentdm_refresh") != "" {
		w.Header().Set("X-Error-Code", "GatedRepo")
		w.WriteHeader(403)
		return
	}
	if f.HoldRefresh.Load() && r.URL.Query().Get("opentdm_refresh") != "" {
		f.refreshOnce.Do(func() { close(f.RefreshEntered) })
		<-r.Context().Done()
		return
	}
	commit := Commit
	if f.Changed.Load() || f.BranchMoved.Load() && strings.Contains(r.URL.Path, "/revision/main") {
		commit = strings.Repeat("b", 40)
	}
	_ = json.NewEncoder(w).Encode(map[string]any{"sha": commit, "siblings": []any{map[string]any{"rfilename": "weights.bin", "size": len(f.Payload), "blobId": strings.Repeat("c", 40), "lfs": map[string]any{"sha256": f.Hash, "size": len(f.Payload)}}}})
}

// redirect 为每个 Range 单独签发地址，复用探测签名到分块请求会被数据端拒绝。
func (f *Fixture) redirect(w http.ResponseWriter, r *http.Request) {
	w.Header().Set("X-Repo-Commit", Commit)
	w.Header().Set("X-Linked-Etag", `"`+f.Hash+`"`)
	w.Header().Set("X-Linked-Size", fmt.Sprint(len(f.Payload)))
	stamp := time.Now().Add(time.Hour).Unix()
	old := f.Expire.Load() && r.URL.Query().Get("opentdm_refresh") == "" && r.Header.Get("Range") != "bytes=0-0"
	if old {
		stamp = time.Now().Add(-time.Hour).Unix()
	}
	query := url.Values{"Signature": {"fixture-signed-address-secret"}, "Expires": {fmt.Sprint(stamp)}, "range": {r.Header.Get("Range")}}
	if old {
		query.Set("old", "1")
	}
	http.Redirect(w, r, "https://cdn.fixture.invalid/file?"+query.Encode(), 302)
}

// body 返回真实偏移内容或受控故障；首轮八路一起过期，使刷新合并测试具有确定性。
func (f *Fixture) body(w http.ResponseWriter, r *http.Request) {
	if r.Header.Get("Range") != r.URL.Query().Get("range") {
		f.t.Error("签名被用于另一个 Range")
		w.WriteHeader(403)
		return
	}
	if r.URL.Query().Get("old") == "1" {
		if f.ExpiredRequests.Add(1) == 8 {
			close(f.expiredWave)
		}
		select {
		case <-f.expiredWave:
		case <-r.Context().Done():
			return
		}
		w.WriteHeader(403)
		return
	}
	if f.Forbidden.Load() && r.Header.Get("Range") != "bytes=0-0" {
		w.WriteHeader(403)
		return
	}
	validator := `"transport-validator"`
	if f.ValidatorChanged.Load() {
		validator = `"transport-validator-2"`
	}
	// 同内容换 CDN 校验器时，旧 If-Range 不能继续成功，用真实 200 降级揭露调用端错误。
	if condition := r.Header.Get("If-Range"); condition != "" && condition != validator {
		w.Header().Set("Content-Length", fmt.Sprint(len(f.Payload)))
		w.WriteHeader(200)
		_, _ = w.Write(f.Payload)
		return
	}
	start, end := int64(0), int64(len(f.Payload)-1)
	if _, err := fmt.Sscanf(r.Header.Get("Range"), "bytes=%d-%d", &start, &end); err != nil || start < 0 || end >= int64(len(f.Payload)) || start > end {
		w.WriteHeader(416)
		return
	}
	w.Header().Set("Content-Length", fmt.Sprint(end-start+1))
	w.Header().Set("Content-Range", fmt.Sprintf("bytes %d-%d/%d", start, end, len(f.Payload)))
	w.Header().Set("ETag", validator)
	w.WriteHeader(206)
	data := append([]byte(nil), f.Payload[start:end+1]...)
	if f.Corrupt.Load() {
		data[0] ^= 1
	}
	// 探测响应不能被闸门拦住；正文先写真实前缀，再等待暂停或退出取消。
	if f.HoldBody.Load() && len(data) > 1 {
		_, _ = w.Write(data[:min(32, len(data))])
		w.(http.Flusher).Flush()
		<-r.Context().Done()
		return
	}
	_, _ = w.Write(data)
}
