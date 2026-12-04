package diagnostics

import (
	"strings"
	"testing"
)

// TestCredentialRedaction 覆盖完整 URL、独立凭据头、已知令牌片段及编码值，保留可诊断的 HTTP 状态。
func TestCredentialRedaction(t *testing.T) {
	source := "https://tester:pass-word@example.org/file?token=signed%2Fsecret"
	text := "HTTP 403 " + source + "\nAuthorization: Bearer private-token\nCookie=session=private-cookie\n片段 pass-word signed/secret signed%2Fsecret"
	clean := ForSource(text, source)
	for _, secret := range []string{"tester", "pass-word", "example.org", "signed/secret", "signed%2Fsecret", "private-token", "private-cookie"} {
		if strings.Contains(clean, secret) {
			t.Fatalf("泄露凭据 %s：%s", secret, clean)
		}
	}
	if !strings.Contains(clean, "HTTP 403") {
		t.Fatal("脱敏丢失状态码")
	}
}
