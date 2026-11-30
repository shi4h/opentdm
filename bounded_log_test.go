package main

import (
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"
)

// TestBoundedLog 验证并发记录仍受容量限制、保留最近一条且不落盘 URL 和凭据头。
func TestBoundedLog(t *testing.T) {
	file, err := os.Create(filepath.Join(t.TempDir(), "desktop.log"))
	if err != nil {
		t.Fatal(err)
	}
	defer file.Close()
	writer := &boundedLog{file: file, limit: 1024}
	var callers sync.WaitGroup
	for index := range 100 {
		callers.Go(func() {
			data := []byte(fmt.Sprintf("记录 %d https://user:password@example.org/file?token=private\n", index))
			if n, err := writer.Write(data); err != nil || n != len(data) {
				t.Errorf("日志写入失败：%d %v", n, err)
			}
		})
	}
	callers.Wait()
	if _, err := writer.Write([]byte("最后记录\nAuthorization: Bearer secret-header\n")); err != nil {
		t.Fatal(err)
	}
	data, err := os.ReadFile(file.Name())
	if err != nil {
		t.Fatal(err)
	}
	if len(data) > 1024 || !strings.Contains(string(data), "最后记录") {
		t.Fatal("日志容量或保留边界错误")
	}
	for _, secret := range []string{"password", "example.org", "private", "secret-header"} {
		if strings.Contains(string(data), secret) {
			t.Fatalf("日志泄露 %s", secret)
		}
	}
}
