// Package diagnostics 提供展示、复制和日志共用的脱敏边界，不保留原始网络凭据。
package diagnostics

import (
	"net/url"
	"regexp"
	"strings"
)

var urls = regexp.MustCompile(`(?i)https?://[^\s"<>]+`)
var headers = regexp.MustCompile(`(?im)(authorization|proxy-authorization|cookie|set-cookie)\s*[:=][^\r\n]*`)

// Redact 隐藏完整链接和凭据头；保留不含链接的阶段、HTTP 状态和操作系统原因。
func Redact(text string) string {
	text = urls.ReplaceAllString(text, "[下载链接已隐藏]")
	return headers.ReplaceAllString(text, "$1: [已隐藏]")
}

// ForSource 额外移除已知源凭据及查询值，覆盖库错误只回显凭据片段而不包含完整 URL 的情况。
func ForSource(text, source string) string {
	text = Redact(text)
	parsed, err := url.Parse(source)
	if err != nil {
		return text
	}
	secrets := []string{}
	if parsed.User != nil {
		password, _ := parsed.User.Password()
		secrets = append(secrets, parsed.User.Username(), password)
	}
	// 查询参数可能是签名或访问令牌，一律不进入诊断；原始任务 URL 仍仅在独立库中供下载使用。
	for _, values := range parsed.Query() {
		secrets = append(secrets, values...)
	}
	for _, secret := range secrets {
		if secret == "" {
			continue
		}
		for _, value := range []string{secret, url.QueryEscape(secret), url.PathEscape(secret)} {
			text = strings.ReplaceAll(text, value, "[已隐藏]")
		}
	}
	return text
}
