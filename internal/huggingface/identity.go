// Package huggingface 解析固定版本的模型单文件，长期身份与短期 HTTP 地址分开管理。
package huggingface

import (
	"encoding/hex"
	"errors"
	"net/url"
	"strings"
)

const origin = "https://huggingface.co"

type Identity struct {
	Repository string `json:"repository"`
	Path       string `json:"path"`
	Revision   string `json:"revision"`
	Commit     string `json:"commit"`
	OID        string `json:"oid"`
	OIDKind    string `json:"oidKind"`
	Size       int64  `json:"size"`
}

// validSegments 防止解码后的相对路径、控制字符或空段改变仓库与文件边界。
func validSegments(value string) bool {
	if strings.ContainsAny(value, "\\\x00\r\n") || value == "" {
		return false
	}
	for _, part := range strings.Split(value, "/") {
		if part == "" || part == "." || part == ".." {
			return false
		}
	}
	return true
}

// Parse 只识别精确 HF origin 的明确模型文件；其他地址仍由普通 HTTP 任务处理。
func Parse(raw string) (*Identity, error) {
	u, err := url.Parse(raw)
	if err != nil {
		return nil, errors.New("下载链接格式无效")
	}
	if !strings.EqualFold(u.Hostname(), "huggingface.co") {
		return nil, nil
	}
	invalid := errors.New("请使用 HuggingFace 模型的 blob 或 resolve 文件链接；Token 请在 HF 凭据中单独设置")
	if u.Scheme != "https" || !strings.EqualFold(u.Host, "huggingface.co") || u.User != nil {
		return nil, invalid
	}
	parts := strings.Split(strings.TrimPrefix(u.EscapedPath(), "/"), "/")
	marker := -1
	// 限定模式位置；歧义不能猜成另一个仓库，也不将 datasets/spaces 当成模型。
	for _, i := range []int{1, 2} {
		if len(parts) >= i+3 && (parts[i] == "blob" || parts[i] == "resolve") {
			if marker != -1 {
				return nil, invalid
			}
			marker = i
		}
	}
	if marker < 1 || parts[0] == "datasets" || parts[0] == "spaces" {
		return nil, invalid
	}
	for i, part := range parts {
		parts[i], err = url.PathUnescape(part)
		if err != nil || !validSegments(parts[i]) || (i != marker+1 && strings.Contains(parts[i], "/")) {
			return nil, invalid
		}
	}
	query, err := url.ParseQuery(u.RawQuery)
	if err != nil {
		return nil, invalid
	}
	for key, values := range query {
		if key != "download" || len(values) != 1 || (values[0] != "true" && values[0] != "false") {
			return nil, invalid
		}
	}
	return &Identity{Repository: strings.Join(parts[:marker], "/"), Revision: parts[marker+1], Path: strings.Join(parts[marker+2:], "/")}, nil
}

// validHex 对持久化哈希采用固定长度校验，避免任务库将文件身份变成任意 URL 路径。
func validHex(value string, length int) bool {
	if len(value) != length {
		return false
	}
	_, err := hex.DecodeString(value)
	return err == nil && value == strings.ToLower(value)
}

// Validate 只校验已保存身份，不联网；未知或损坏身份不能跨重启自动映射到当前 main。
func (i Identity) Validate() error {
	if !validSegments(i.Repository) || len(strings.Split(i.Repository, "/")) > 2 || !validSegments(i.Path) || !validSegments(i.Revision) || !validHex(i.Commit, 40) || i.Size <= 0 {
		return errors.New("HuggingFace 文件身份无效，已保留原任务")
	}
	if i.OIDKind == "lfs-sha256" && validHex(i.OID, 64) || i.OIDKind == "git-blob-sha1" && validHex(i.OID, 40) {
		return nil
	}
	return errors.New("HuggingFace 内容摘要类型或格式无效")
}

// escapePath 保留文件子目录结构，并单独编码每段，避免将编码斜杠误当成 revision 分隔。
func escapePath(value string) string {
	parts := strings.Split(value, "/")
	for index := range parts {
		parts[index] = url.PathEscape(parts[index])
	}
	return strings.Join(parts, "/")
}

// URL 返回不含凭据和短期签名的固定提交直链，只有这类地址可以进入任务库。
func (i Identity) URL() string {
	return origin + "/" + escapePath(i.Repository) + "/resolve/" + url.PathEscape(i.Commit) + "/" + escapePath(i.Path)
}

// SHA256 仅为来源声明的 LFS 原始文件摘要返回值，Git blob 标识不能当作原始文件 SHA-256。
func (i Identity) SHA256() string {
	if i.OIDKind == "lfs-sha256" {
		return i.OID
	}
	return ""
}

// sameContent 比较稳定内容身份，传输 CDN 的 ETag 不参与文件身份推断。
func (i Identity) sameContent(other Identity) bool {
	return i.Repository == other.Repository && i.Path == other.Path && i.Commit == other.Commit && i.OIDKind == other.OIDKind && i.OID == other.OID && i.Size == other.Size
}
