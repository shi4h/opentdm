package main

import (
	"errors"
	"net/url"
	"strings"
	"testing"
)

type modelLink struct{ Repository, Revision, Filename, ResolveURL string }

// normalizeModelLink 验证拟支持的模型文件输入契约；这里只做测试原型，不改变桌面 URL 处理。
func normalizeModelLink(raw string) (modelLink, error) {
	invalid := errors.New("需要可信 HuggingFace 模型的明确文件链接")
	u, err := url.Parse(raw)
	if err != nil || u.Scheme != "https" || !strings.EqualFold(u.Host, "huggingface.co") || u.User != nil {
		return modelLink{}, invalid
	}
	parts := strings.Split(strings.TrimPrefix(u.EscapedPath(), "/"), "/")
	marker := -1
	// 仓库名也可能叫 blob；仅检查合法模式位置，多个解释成立时拒绝猜测另一份文件。
	for _, i := range []int{1, 2} {
		if len(parts) >= i+3 && (parts[i] == "blob" || parts[i] == "resolve") {
			if marker != -1 {
				return modelLink{}, invalid
			}
			marker = i
		}
	}
	if marker < 1 || marker > 2 || len(parts) < marker+3 || parts[0] == "datasets" || parts[0] == "spaces" {
		return modelLink{}, invalid
	}
	decoded := make([]string, len(parts))
	for i, part := range parts {
		decoded[i], err = url.PathUnescape(part)
		if err != nil || decoded[i] == "" || strings.ContainsAny(decoded[i], "\x00\r\n\\") {
			return modelLink{}, invalid
		}
		// revision 的编码斜杠有语义；其他位置不能借编码改变仓库或相对目录边界。
		if i != marker+1 && strings.Contains(decoded[i], "/") {
			return modelLink{}, invalid
		}
		if decoded[i] == "." || decoded[i] == ".." {
			return modelLink{}, invalid
		}
	}
	query, err := url.ParseQuery(u.RawQuery)
	if err != nil {
		return modelLink{}, invalid
	}
	for key, values := range query {
		if key != "download" || len(values) != 1 || (values[0] != "true" && values[0] != "false") {
			return modelLink{}, invalid
		}
	}
	parts[marker] = "resolve"
	// 页面行号和下载显示参数不是资源身份，不保存为签名地址或长期文件标识。
	return modelLink{Repository: strings.Join(decoded[:marker], "/"), Revision: decoded[marker+1], Filename: strings.Join(decoded[marker+2:], "/"), ResolveURL: "https://huggingface.co/" + strings.Join(parts, "/")}, nil
}

// TestModelLinkContract 覆盖页面与直链、编码 revision、文件子目录，并拒绝仓库根和不可信主机。
func TestModelLinkContract(t *testing.T) {
	for _, input := range []string{
		"https://huggingface.co/owner/model/blob/main/folder/weights.safetensors?download=true#L3",
		"https://huggingface.co/owner/model/resolve/main/folder/weights.safetensors",
	} {
		link, err := normalizeModelLink(input)
		if err != nil || link.Repository != "owner/model" || link.Revision != "main" || link.Filename != "folder/weights.safetensors" || link.ResolveURL != "https://huggingface.co/owner/model/resolve/main/folder/weights.safetensors" {
			t.Fatalf("规范化失败：%+v / %v", link, err)
		}
	}
	encoded, err := normalizeModelLink("https://huggingface.co/owner/model/blob/refs%2Fpr%2F1/weights.bin")
	if err != nil || encoded.Revision != "refs/pr/1" || !strings.Contains(encoded.ResolveURL, "refs%2Fpr%2F1") {
		t.Fatal("编码分支被错误拆分")
	}
	// 单段历史仓库与名称包含模式词的 namespace 都按实际位置解析，不扫描首个 blob 字样。
	legacy, err := normalizeModelLink("https://huggingface.co/bert-base-uncased/resolve/main/config.json")
	if err != nil || legacy.Repository != "bert-base-uncased" {
		t.Fatal("历史仓库入口解析错误")
	}
	named, err := normalizeModelLink("https://huggingface.co/blob/model/resolve/main/config.json")
	if err != nil || named.Repository != "blob/model" {
		t.Fatal("误把仓库命名空间当成模式")
	}
	for _, input := range []string{
		"https://huggingface.co/owner/model", "https://huggingface.co/owner/model/tree/main", "https://huggingface.co/datasets/owner/repo/resolve/main/file",
		"https://huggingface.co.evil.invalid/owner/model/resolve/main/file", "https://user:password@huggingface.co/owner/model/resolve/main/file",
		"https://huggingface.co/owner/model/resolve/main/%2e%2e/file", "https://huggingface.co/owner/model/resolve/main/file?token=fixture-token",
		"https://us.aws.cdn.hf.co/file?Signature=fixture", "http://huggingface.co/owner/model/resolve/main/file",
		"https://huggingface.co/owner/blob/resolve/main/file",
	} {
		if _, err := normalizeModelLink(input); err == nil {
			t.Fatal("接受了不在 HF 文件来源契约内的地址")
		}
	}
}
