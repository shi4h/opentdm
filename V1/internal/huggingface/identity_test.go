package huggingface

import (
	"context"
	"errors"
	"net/http"
	"strings"
	"testing"

	"opentdm/internal/transfer"
)

// TestParseAndPersistedIdentity 验证正式链接解析保留编码分支，拒绝不明确或含凭据的 HF 地址。
func TestParseAndPersistedIdentity(t *testing.T) {
	for _, raw := range []string{"https://huggingface.co/owner/model/blob/refs%2Fpr%2F1/folder/weights.bin?download=true#L1", "https://huggingface.co/owner/model/resolve/refs%2Fpr%2F1/folder/weights.bin"} {
		id, err := Parse(raw)
		if err != nil || id == nil || id.Repository != "owner/model" || id.Revision != "refs/pr/1" || id.Path != "folder/weights.bin" {
			t.Fatal("文件身份解析错误")
		}
		id.Commit = strings.Repeat("a", 40)
		id.OID = strings.Repeat("b", 64)
		id.OIDKind = "lfs-sha256"
		id.Size = 12
		if err := id.Validate(); err != nil || !strings.Contains(id.URL(), "/resolve/"+id.Commit+"/") || strings.Contains(id.URL(), "download=") {
			t.Fatal("固定身份不能安全持久化")
		}
	}
	for _, raw := range []string{"http://huggingface.co/owner/model/resolve/main/file", "https://user:pass@huggingface.co/owner/model/resolve/main/file", "https://huggingface.co/owner/model", "https://huggingface.co/owner/model/resolve/main/%2e%2e/file", "https://huggingface.co/owner/model/resolve/main/file?token=secret", "https://huggingface.co/datasets/owner/repo/resolve/main/file", "https://huggingface.co/owner/blob/resolve/main/file"} {
		if _, err := Parse(raw); err == nil {
			t.Fatal("接受了不安全或歧义 HF 文件链接")
		}
	}
	if id, err := Parse("https://huggingface.co.evil.invalid/file"); id != nil || err != nil {
		t.Fatal("普通来源被误认成 HF")
	}
}

type failingTransport struct{}

// RoundTrip 模拟错误链回显 Token 与签名地址，来源模块必须对外提供固定错误而非原文。
func (failingTransport) RoundTrip(*http.Request) (*http.Response, error) {
	return nil, errors.New("hf_fixtureSensitiveValue https://cdn.invalid/file?Signature=fixture-signature")
}

// TestNetworkErrorRedaction 公开探测错误不含任何凭据片段，但仍可保留底层错误链供分类使用。
func TestNetworkErrorRedaction(t *testing.T) {
	client := New(nil, &http.Client{Transport: failingTransport{}})
	engine := transfer.New()
	defer engine.Close()
	_, _, err := client.Prepare(context.Background(), "https://huggingface.co/owner/model/blob/main/file.bin", engine)
	if err == nil || strings.Contains(err.Error(), "Sensitive") || strings.Contains(err.Error(), "Signature") {
		t.Fatal("来源错误回显凭据")
	}
}
