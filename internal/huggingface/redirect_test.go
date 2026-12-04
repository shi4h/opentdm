package huggingface

import (
	"context"
	"io"
	"net/http"
	"strings"
	"testing"
)

type redirectTransport struct {
	location string
	calls    int
}

type aliasTransport struct{ calls int }

// RoundTrip 模拟官方同源别名，认证只用于已验证的相同 origin。
func (a *aliasTransport) RoundTrip(req *http.Request) (*http.Response, error) {
	a.calls++
	if a.calls == 1 {
		return &http.Response{StatusCode: 307, Header: http.Header{"Location": []string{"https://huggingface.co/api/canonical"}}, Body: io.NopCloser(strings.NewReader("")), Request: req}, nil
	}
	return &http.Response{StatusCode: 200, Header: make(http.Header), Body: io.NopCloser(strings.NewReader("{}")), Request: req}, nil
}

// RoundTrip 记录请求次数并返回受控重定向，验证不安全地址在第二个请求之前被拒绝。
func (r *redirectTransport) RoundTrip(req *http.Request) (*http.Response, error) {
	r.calls++
	return &http.Response{StatusCode: 302, Header: http.Header{"Location": []string{r.location}}, Body: io.NopCloser(strings.NewReader("")), Request: req}, nil
}

// TestRedirectBoundaries 拒绝降级和地址中的认证信息，并对同源循环设置真实跳转上限。
func TestRedirectBoundaries(t *testing.T) {
	identity := Identity{Repository: "owner/model", Path: "file.bin", Revision: "main", Commit: strings.Repeat("a", 40), OID: strings.Repeat("b", 64), OIDKind: "lfs-sha256", Size: 12}
	for _, location := range []string{"http://cdn.invalid/file", "https://user:password@cdn.invalid/file", "https://huggingface.co/loop"} {
		transport := &redirectTransport{location: location}
		client := New(func() (string, error) { return "hf_fixtureReadToken123", nil }, &http.Client{Transport: transport})
		_, err := client.Open(identity).Request(context.Background(), map[string]string{"Range": "bytes=0-0"})
		if err == nil {
			t.Fatal("接受了不安全跳转或无限循环")
		}
		want := 1
		if strings.HasSuffix(location, "/loop") {
			want = 10
		}
		if transport.calls != want {
			t.Fatalf("跳转次数=%d，预期=%d", transport.calls, want)
		}
		if strings.Contains(err.Error(), "password") || strings.Contains(err.Error(), "hf_fixture") {
			t.Fatal("错误泄露认证信息")
		}
	}
}

// TestMetadataRedirectTrust 同源元数据别名可读取，外部跳转和循环在有限次数内拒绝。
func TestMetadataRedirectTrust(t *testing.T) {
	alias := &aliasTransport{}
	client := New(nil, &http.Client{Transport: alias})
	resp, err := client.metadataRequest(context.Background(), origin+"/api/alias")
	if err != nil {
		t.Fatal(err)
	}
	resp.Body.Close()
	if resp.StatusCode != 200 || alias.calls != 2 {
		t.Fatal("同源别名没有正确解析")
	}
	for _, location := range []string{"https://foreign.invalid/metadata", "https://huggingface.co/loop"} {
		transport := &redirectTransport{location: location}
		client := New(nil, &http.Client{Transport: transport})
		if _, err := client.metadataRequest(context.Background(), origin+"/api/alias"); err == nil {
			t.Fatal("接受不可信元数据跳转")
		}
		want := 1
		if strings.HasSuffix(location, "/loop") {
			want = 5
		}
		if transport.calls != want {
			t.Fatal("元数据跳转次数错误")
		}
	}
}
