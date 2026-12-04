package huggingface

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"path"
	"strings"
	"time"

	"opentdm/internal/requestlimit"
	"opentdm/internal/transfer"
)

type Client struct {
	http  *http.Client
	token func() (string, error)
}

type sourceError struct {
	message string
	cause   error
}

// isHubOrigin 统一认证与跳转判断，大小写等价但端口、协议和其他相似域名不能扩大可信范围。
func isHubOrigin(u *url.URL) bool {
	return u != nil && u.Scheme == "https" && strings.EqualFold(u.Host, "huggingface.co") && u.User == nil
}

// Error 只公开受控原因，不回显 Token、远端正文或带签名的 URL。
func (e *sourceError) Error() string { return e.message }

// Unwrap 保留取消和可重试的底层类别，错误展示仍使用已脱敏的外层消息。
func (e *sourceError) Unwrap() error { return e.cause }

// New 接收凭据读取与 HTTP 依赖，精确控制跳转；默认不读取任何系统 HF 环境变量或 SDK 文件。
func New(token func() (string, error), client *http.Client) *Client {
	if client == nil {
		client = transfer.NewHTTPClient()
	}
	copyClient := *client
	// 本应用只使用显式 Token，不继承调用者 Cookie jar 的浏览器或站点认证状态。
	copyClient.Jar = nil
	copyClient.CheckRedirect = func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }
	if token == nil {
		token = func() (string, error) { return "", nil }
	}
	return &Client{http: &copyClient, token: token}
}

// Close 在管理器已停止来源工作后释放空闲连接，不影响普通 HTTP 引擎的连接池。
func (c *Client) Close() { c.http.CloseIdleConnections() }

// request 在可信 origin 上才附加账户 Token，数据主机只得到范围与版本条件；所有跳转手动处理。
func (c *Client) request(ctx context.Context, raw string, headers map[string]string) (*http.Response, error) {
	u, err := url.Parse(raw)
	if err != nil || u.Scheme != "https" || u.User != nil {
		return nil, &sourceError{message: "HuggingFace 返回了不安全的下载地址"}
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, raw, nil)
	if err != nil {
		return nil, &sourceError{message: "无法创建 HuggingFace 下载请求"}
	}
	req.Header.Set("Accept-Encoding", "identity")
	req.Header.Set("User-Agent", "OpenTDM/0.1")
	for key, value := range headers {
		if key == "Range" || key == "If-Range" {
			req.Header.Set(key, value)
		}
	}
	// 每次可信来源请求读取当前凭据，替换或清除后不沿用旧 Session 中缓存的 Token。
	if isHubOrigin(u) {
		token, err := c.token()
		if err != nil {
			return nil, &sourceError{message: "HF Token 无法读取，请重新设置", cause: err}
		}
		if token != "" {
			req.Header.Set("Authorization", "Bearer "+token)
		}
		req.Header.Set("Cache-Control", "no-cache")
		req.Header.Set("Pragma", "no-cache")
	}
	resp, err := c.http.Do(req)
	if err != nil {
		return nil, &sourceError{message: "HuggingFace 请求失败，请检查网络后重试", cause: err}
	}
	return resp, nil
}

// statusError 将来源认证与普通数据故障区分，保留状态码和退避信息但丢弃不可信错误正文。
func statusError(resp *http.Response) error {
	message := fmt.Sprintf("HuggingFace 返回 HTTP %d", resp.StatusCode)
	switch resp.StatusCode {
	case 401:
		message = "HF 数据地址拒绝访问，请重试原任务以重新校验来源"
		if resp.Request != nil && isHubOrigin(resp.Request.URL) {
			message = "需要 HF Token，请在 HF 凭据中配置已有读取权限的 Token"
			if resp.Request.Header.Get("Authorization") != "" {
				message = "HF Token 无效或已失效，请重新设置后重试"
			}
		}
	case 403:
		message = "HF 数据地址被拒绝，请重试原任务重新校验；持续失败时请检查下载源限制"
		if resp.Request != nil && isHubOrigin(resp.Request.URL) {
			message = "当前 Token 或账号没有该文件的读取权限"
			if resp.Header.Get("X-Error-Code") == "GatedRepo" {
				message = "账号尚未获准访问该模型，请在 HuggingFace 申请权限后重试"
			}
		} else if resp.Request != nil && expired(resp.Request.URL.String()) {
			// CDN 的 403 不能证明账户无权；已识别过期且刷新仍被拒绝时明确报告地址问题。
			message = "HF 数据地址已过期，重新获取后仍不可用，请稍后重试原任务"
		}
	case 404:
		message = "模型、文件或版本不存在，或当前账号无法访问"
	}
	return &sourceError{message: message, cause: transfer.HTTPError(resp.StatusCode, resp.Header)}
}

type modelInfo struct {
	SHA      string `json:"sha"`
	Siblings []struct {
		Name string `json:"rfilename"`
		Size int64  `json:"size"`
		Blob string `json:"blobId"`
		LFS  *struct {
			SHA  string `json:"sha256"`
			Size int64  `json:"size"`
		} `json:"lfs"`
	} `json:"siblings"`
}

// metadataRequest 允许官方同源仓库别名跳转，但绝不把带认证的元数据请求交给其他站点。
func (c *Client) metadataRequest(ctx context.Context, raw string) (*http.Response, error) {
	for hop := 0; hop < 5; hop++ {
		resp, err := c.request(ctx, raw, nil)
		if err != nil {
			return nil, err
		}
		if resp.StatusCode != 301 && resp.StatusCode != 302 && resp.StatusCode != 307 && resp.StatusCode != 308 {
			return resp, nil
		}
		location, err := resp.Location()
		resp.Body.Close()
		if err != nil || !isHubOrigin(location) {
			return nil, errors.New("HF 文件信息跳转到不可信地址，已停止")
		}
		raw = location.String()
	}
	return nil, errors.New("HF 文件信息重定向次数过多")
}

// resolve 仅获取指定模型版本的文件元数据，固定 commit；元数据读取有界，不自动下载其他文件。
func (c *Client) resolve(ctx context.Context, requested Identity, refresh bool) (Identity, error) {
	ctx = requestlimit.Control(ctx)
	// 元数据有总超时，正文只受引擎无数据超时控制，不能给百 GB 文件设置整个响应的短截止。
	ctx, cancel := context.WithTimeout(ctx, 30*time.Second)
	defer cancel()
	ref := requested.Revision
	if requested.Commit != "" {
		ref = requested.Commit
	}
	raw := origin + "/api/models/" + escapePath(requested.Repository) + "/revision/" + url.PathEscape(ref) + "?blobs=true"
	if refresh {
		raw += "&opentdm_refresh=" + fmt.Sprint(time.Now().UnixNano())
	}
	resp, err := c.metadataRequest(ctx, raw)
	if err != nil {
		return Identity{}, err
	}
	defer resp.Body.Close()
	if resp.StatusCode != 200 {
		return Identity{}, statusError(resp)
	}
	// JSON 超限或损坏都使用固定错误，不将远端字符串或凭据回显给任务界面。
	data, err := io.ReadAll(io.LimitReader(resp.Body, 4*1024*1024+1))
	if err != nil {
		return Identity{}, &sourceError{message: "读取 HF 文件信息失败", cause: err}
	}
	var info modelInfo
	if len(data) > 4*1024*1024 || json.Unmarshal(data, &info) != nil {
		return Identity{}, errors.New("HF 文件信息过大或格式无效")
	}
	for _, file := range info.Siblings {
		if file.Name != requested.Path {
			continue
		}
		result := requested
		result.Commit, result.Size, result.OID, result.OIDKind = info.SHA, file.Size, file.Blob, "git-blob-sha1"
		if file.LFS != nil {
			result.Size, result.OID, result.OIDKind = file.LFS.Size, file.LFS.SHA, "lfs-sha256"
		}
		if err := result.Validate(); err != nil {
			return Identity{}, err
		}
		if requested.Commit != "" && !requested.sameContent(result) {
			return Identity{}, errors.New("HF 固定版本的文件身份发生变化，已保留原断点")
		}
		return result, nil
	}
	return Identity{}, errors.New("该模型版本中没有指定文件，请检查文件链接")
}

// Prepare 将页面或直链解析为固定身份，再通过正式引擎探测真实下载能力。
func (c *Client) Prepare(ctx context.Context, raw string, engine *transfer.Engine) (*Identity, transfer.Metadata, error) {
	link, err := Parse(raw)
	if err != nil || link == nil {
		return nil, transfer.Metadata{}, err
	}
	ctx, cancel := context.WithTimeout(ctx, 40*time.Second)
	defer cancel()
	identity, err := c.resolve(ctx, *link, false)
	if err != nil {
		return nil, transfer.Metadata{}, err
	}
	meta, err := c.probe(ctx, identity, engine)
	return &identity, meta, err
}

// Revalidate 恢复时只核对已保存的固定身份，不追随用户原始分支的新提交。
func (c *Client) Revalidate(ctx context.Context, identity Identity, engine *transfer.Engine) (transfer.Metadata, error) {
	ctx, cancel := context.WithTimeout(ctx, 40*time.Second)
	defer cancel()
	if err := identity.Validate(); err != nil {
		return transfer.Metadata{}, err
	}
	if _, err := c.resolve(ctx, identity, true); err != nil {
		return transfer.Metadata{}, err
	}
	return c.probe(ctx, identity, engine)
}

// probe 保留终端 CDN ETag 作为 HTTP 验证器，文件名取明确路径，绝不以 Xet 哈希冒充文件名或 SHA-256。
func (c *Client) probe(ctx context.Context, identity Identity, engine *transfer.Engine) (transfer.Metadata, error) {
	meta, err := engine.ProbeSource(ctx, c.Open(identity))
	if err != nil {
		return transfer.Metadata{}, err
	}
	if meta.Size != identity.Size {
		return transfer.Metadata{}, errors.New("HF 实际文件大小与固定身份不一致")
	}
	meta.Filename = path.Base(identity.Path)
	return meta, nil
}
