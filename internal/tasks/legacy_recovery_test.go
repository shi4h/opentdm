package tasks

import (
	"bytes"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"opentdm/internal/transfer"
)

// TestLegacyUnversionedRecovery 保留旧无版本分块及原失败次数；加载、重试、保存重启均不能重新切块或清空。
func TestLegacyUnversionedRecovery(t *testing.T) {
	for _, kind := range []string{"partial", "complete", "oversized", "single"} {
		t.Run(kind, func(t *testing.T) {
			var requests atomic.Int32
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				requests.Add(1)
				if r.Header.Get("Range") != "bytes=0-0" {
					t.Error("不应请求旧分块正文")
					w.WriteHeader(400)
					return
				}
				w.Header().Set("Content-Range", "bytes 0-0/8")
				w.Header().Set("Content-Length", "1")
				w.WriteHeader(206)
				_, _ = w.Write([]byte("a"))
			}))
			defer server.Close()
			root := t.TempDir()
			data, downloads := filepath.Join(root, "data"), filepath.Join(root, "downloads")
			id := strings.Repeat("a", 32)
			chunkDir := filepath.Join(data, "chunks", id)
			if err := os.MkdirAll(chunkDir, 0700); err != nil {
				t.Fatal(err)
			}
			chunks := []transfer.Chunk{{Start: 0, End: 3, Downloaded: 2}, {Start: 4, End: 7}}
			contents := [][]byte{[]byte("aa"), {}}
			// 旧记录没有新策略标记；完整或超长文件都不能被长度核对洗成可信的新记录。
			if kind == "complete" || kind == "oversized" {
				chunks = []transfer.Chunk{{Start: 0, End: 3, Downloaded: 4, Complete: true}, {Start: 4, End: 7, Downloaded: 4, Complete: true}}
				contents = [][]byte{[]byte("aaaa"), []byte("bbbb")}
				if kind == "oversized" {
					contents[0] = []byte("aaaaa")
				}
			}
			if kind == "single" {
				chunks = []transfer.Chunk{{Start: 0, End: 7, Downloaded: 2}}
				contents = contents[:1]
			}
			for i, content := range contents {
				if err := os.WriteFile(filepath.Join(chunkDir, fmt.Sprintf("%d.part", i)), content, 0600); err != nil {
					t.Fatal(err)
				}
			}
			old := Record{ID: id, Submission: "old-submit", URL: server.URL, Directory: downloads,
				Meta: transfer.Metadata{Filename: "old.bin", Size: 8, Ranges: true}, State: "failed",
				Error: "分块 1：unexpected EOF", ErrorAt: time.Date(2026, 11, 30, 0, 0, 0, 0, time.UTC), ErrorChunk: 1, ErrorAttempts: 3, Chunks: chunks}
			store, err := openStore(data)
			if err != nil {
				t.Fatal(err)
			}
			err = store.save([]Record{old})
			closeErr := store.close()
			if err != nil || closeErr != nil {
				t.Fatalf("旧库准备失败：%v / %v", err, closeErr)
			}
			manager, err := New(data, downloads)
			if err != nil {
				t.Fatal(err)
			}
			// 所有断言之前登记清理，失败时也释放实例锁，不污染测试目录。
			stopped := false
			defer func() {
				if !stopped {
					stopManager(t, manager)
				}
			}()
			view := manager.Details(id)
			if requests.Load() != 0 || view.ErrorAttempts != 3 || view.ErrorAttemptLimit != 0 || !view.ErrorAt.Equal(old.ErrorAt) || len(view.Chunks) != len(chunks) {
				t.Fatal("加载修改了旧事实或自动联网")
			}
			diagnostic, err := manager.Diagnostic(id)
			if err != nil || !strings.Contains(diagnostic, "3 次") || !strings.Contains(diagnostic, "上限：未记录") {
				t.Fatal("历史诊断伪造了新预算")
			}
			if result := manager.Retry(id); result.Error == "" {
				t.Fatal("不可信历史断点被接受")
			}
			stopManager(t, manager)
			stopped = true
			// 再次重启验证持久化没有把历史下标布局转换成新版单块。
			reloaded, err := New(data, downloads)
			if err != nil {
				t.Fatal(err)
			}
			defer stopManager(t, reloaded)
			if len(reloaded.Details(id).Chunks) != len(chunks) {
				t.Fatal("保存改变了旧分块布局")
			}
			for i, want := range contents {
				actual, err := os.ReadFile(filepath.Join(chunkDir, fmt.Sprintf("%d.part", i)))
				if err != nil || !bytes.Equal(actual, want) {
					t.Fatal("原分块被修改或清理")
				}
			}
		})
	}
}

// TestFullResponseResumeAfterRestart 新版无版本单响应任务重启后仍可明确从头重下，不误当成历史混拼。
func TestFullResponseResumeAfterRestart(t *testing.T) {
	source, server := newResumeSource(t, true)
	source.validator = ""
	manager, data, directory := openTestManager(t)
	id := addPartial(t, manager, server.URL, directory)
	if result := manager.Pause(id); result.Error != "" {
		t.Fatal(result)
	}
	stopManager(t, manager)
	reloaded, err := New(data, directory)
	if err != nil {
		t.Fatal(err)
	}
	defer stopManager(t, reloaded)
	if !reloaded.tasks[0].record.Meta.FullResponse || len(reloaded.Details(id).Chunks) != 1 {
		t.Fatal("完整响应策略未持久化")
	}
	source.release()
	if result := reloaded.Resume(id); result.Error != "" || !strings.Contains(result.Notice, "从头") {
		t.Fatal(result)
	}
	checkCompleted(t, reloaded, directory, source.payload)
}
