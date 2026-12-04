package tasks

import (
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

// TestCompletedFileUsesPublishedPath 通过真实下载核对字面路径，并覆盖外部移动及原位置被目录占用。
func TestCompletedFileUsesPublishedPath(t *testing.T) {
	server := httptest.NewServer(rangeHandler([]byte("真实完成文件定位"), nil, nil))
	defer server.Close()
	m, _, directory := openTestManager(t)
	defer stopManager(t, m)
	// 中文、空格、逗号和环境变量形状都是合法文件名，不应被展开或作为 Shell 参数解释。
	name := "中文 $HOME,%TEMP% 文件.bin"
	result := m.Add(AddRequest{Submission: "locate-test", URL: server.URL + "/file.bin", Directory: directory, Filename: name})
	if result.Error != "" {
		t.Fatal(result)
	}
	waitTasks(t, m, func(items []TaskView) bool { return len(items) == 1 && items[0].State == "completed" })
	want := filepath.Join(directory, name)
	path, err := m.CompletedFile(result.ID)
	if err != nil || path != want {
		t.Fatalf("定位路径错误：%q %v", path, err)
	}
	if payload, err := os.ReadFile(path); err != nil || string(payload) != "真实完成文件定位" {
		t.Fatal("定位文件不是实际下载结果")
	}
	// 用户在资源管理器中移动文件后，保留完成历史，明确报告原文件缺失，不退回打开父目录。
	if err := os.Rename(path, path+".moved"); err != nil {
		t.Fatal(err)
	}
	if _, err := m.CompletedFile(result.ID); err == nil || !strings.Contains(err.Error(), "移动或删除") {
		t.Fatalf("未报告文件缺失：%v", err)
	}
	if err := os.Mkdir(path, 0700); err != nil {
		t.Fatal(err)
	}
	if _, err := m.CompletedFile(result.ID); err == nil || !strings.Contains(err.Error(), "普通文件") {
		t.Fatalf("误把目录当完成文件：%v", err)
	}
	view := m.Snapshot().Tasks[0]
	if view.State != "completed" || view.Filename != name {
		t.Fatal("定位失败改变了任务历史")
	}
}

// TestCompletedFileRejectsUnpublishedTask 未发布文件不可定位；暂停断点目录不能冒充完成文件。
func TestCompletedFileRejectsUnpublishedTask(t *testing.T) {
	_, server := newResumeSource(t, true)
	m, _, directory := openTestManager(t)
	defer stopManager(t, m)
	id := addPartial(t, m, server.URL, directory)
	if _, err := m.CompletedFile(id); err == nil {
		t.Fatal("下载中不应允许定位完成文件")
	}
	if result := m.Pause(id); result.Error != "" {
		t.Fatal(result)
	}
	for _, taskID := range []string{id, "missing", ""} {
		if _, err := m.CompletedFile(taskID); err == nil {
			t.Fatalf("未拒绝无完成文件的任务 %s", taskID)
		}
	}
}
