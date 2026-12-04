package credentials

import (
	"bytes"
	"os"
	"path/filepath"
	"testing"

	"golang.org/x/sys/windows"
)

// TestVaultLifecycle 用真实当前用户 DPAPI 验证保存、重载、替换、清除和 profile 隔离，不使用真实凭据。
func TestVaultLifecycle(t *testing.T) {
	directory := t.TempDir()
	vault := New(directory)
	if token, err := vault.Read(); err != nil || token != "" {
		t.Fatal("空凭据状态错误")
	}
	first := "hf_fixtureReadToken123456789"
	if err := vault.Set(first); err != nil {
		t.Fatal(err)
	}
	cipher, err := os.ReadFile(filepath.Join(directory, "hf-token.bin"))
	if err != nil || bytes.Contains(cipher, []byte(first)) {
		t.Fatal("凭据文件含明文或无法读取")
	}
	reloaded := New(directory)
	if token, err := reloaded.Read(); err != nil || token != first {
		t.Fatal("同用户重载不能恢复凭据")
	}
	otherDir := t.TempDir()
	if err := os.WriteFile(filepath.Join(otherDir, "hf-token.bin"), cipher, 0600); err != nil {
		t.Fatal(err)
	}
	if _, err := New(otherDir).Read(); err == nil {
		t.Fatal("密文被另一个 profile 解密")
	}
	// 非法输入不能覆盖原凭据，原子替换后新值可供后续请求读取。
	if err := vault.Set("hf_bad\r\nheader"); err == nil {
		t.Fatal("接受了换行凭据")
	}
	if token, _ := vault.Read(); token != first {
		t.Fatal("非法设置覆盖了原值")
	}
	second := "hf_replacementToken987654321"
	if err := vault.Set(second); err != nil {
		t.Fatal(err)
	}
	if token, err := vault.Read(); err != nil || token != second {
		t.Fatal("替换未生效")
	}
	if err := vault.Clear(); err != nil {
		t.Fatal(err)
	}
	if err := vault.Clear(); err != nil {
		t.Fatal("重复清除不幂等")
	}
	if token, err := vault.Read(); err != nil || token != "" {
		t.Fatal("清除后仍返回旧凭据")
	}
}

// TestVaultCorruption 对损坏和超长密文只反馈受控错误，不能回显可能包含的敏感内容。
func TestVaultCorruption(t *testing.T) {
	directory := t.TempDir()
	for _, data := range [][]byte{[]byte("fixture-secret"), bytes.Repeat([]byte("x"), 16385)} {
		if err := os.WriteFile(filepath.Join(directory, "hf-token.bin"), data, 0600); err != nil {
			t.Fatal(err)
		}
		_, err := New(directory).Read()
		if err == nil || bytes.Contains([]byte(err.Error()), []byte("fixture-secret")) {
			t.Fatal("密文损坏未安全反馈")
		}
	}
}

// TestVaultReplaceFailurePreservesOldValue 用真实独占句柄制造替换失败，旧密文仍可解密且临时文件清理。
func TestVaultReplaceFailurePreservesOldValue(t *testing.T) {
	directory := t.TempDir()
	vault := New(directory)
	first := "hf_originalFixtureValue123"
	if err := vault.Set(first); err != nil {
		t.Fatal(err)
	}
	path, err := windows.UTF16PtrFromString(filepath.Join(directory, "hf-token.bin"))
	if err != nil {
		t.Fatal(err)
	}
	handle, err := windows.CreateFile(path, windows.GENERIC_READ, 0, nil, windows.OPEN_EXISTING, windows.FILE_ATTRIBUTE_NORMAL, 0)
	if err != nil {
		t.Fatal(err)
	}
	writeErr := vault.Set("hf_newFixtureValue456")
	_ = windows.CloseHandle(handle)
	if writeErr == nil {
		t.Fatal("独占旧文件时仍报告替换成功")
	}
	if token, err := vault.Read(); err != nil || token != first {
		t.Fatal("替换失败破坏了旧凭据")
	}
	temporary, err := filepath.Glob(filepath.Join(directory, ".hf-token-*.tmp"))
	if err != nil || len(temporary) != 0 {
		t.Fatal("失败后遗留凭据临时文件")
	}
}
