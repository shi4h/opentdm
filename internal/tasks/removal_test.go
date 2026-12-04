package tasks

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"sync/atomic"
	"testing"
	"time"

	"golang.org/x/sys/windows"
)

// removeIDs 经正式批量入口删除，测试只传入专属临时库中的任务身份。
func removeIDs(m *Manager, ids ...string) BatchControlResult {
	return m.ControlBatch(BatchControlRequest{Action: "Remove", IDs: ids})
}

// lockRemovalFile 用 Windows 共享模式制造真实拒绝删除，不以伪造函数结果代替文件系统错误。
func lockRemovalFile(t *testing.T, filename string) windows.Handle {
	t.Helper()
	path, err := windows.UTF16PtrFromString(filename)
	if err != nil {
		t.Fatal(err)
	}
	handle, err := windows.CreateFile(path, windows.GENERIC_READ, windows.FILE_SHARE_READ|windows.FILE_SHARE_WRITE, nil, windows.OPEN_EXISTING, 0, 0)
	if err != nil {
		t.Fatal(err)
	}
	return handle
}

// TestRemovalActiveQueueCompletedAndReplay 删除活动与排队组不会补位，完成文件保留，陈旧提交与重复删除跨重启保持一致。
func TestRemovalActiveQueueCompletedAndReplay(t *testing.T) {
	bodyGate := make(chan struct{})
	payload := bytes.Repeat([]byte("retained-final"), 2048)
	base := rangeHandler(payload, bodyGate, nil)
	server := httptest.NewServer(base)
	defer server.Close()
	m, data, directory := openTestManager(t)
	ids := addControlTasks(t, m, server.URL, directory, 6)
	// 同一锁内固定六项，取消活动写入之后才清理；成功回执时列表和目录都已移除。
	requireControlSuccess(t, removeIDs(m, ids...), ids)
	if len(m.Snapshot().Tasks) != 0 {
		t.Fatal("删除后仍有记录")
	}
	for _, id := range ids {
		if _, err := os.Stat(filepath.Join(data, "chunks", id)); !errors.Is(err, os.ErrNotExist) {
			t.Fatalf("遗留分块：%s %v", id, err)
		}
	}
	old := AddRequest{Submission: "control-0", URL: server.URL + "/file-0.bin", Directory: directory}
	if result := m.Add(old); result.ID != "" || result.Error == "" {
		t.Fatal("陈旧提交复活已删除任务")
	}
	close(bodyGate)
	created := m.Add(AddRequest{Submission: "finished-file", URL: server.URL + "/finished.bin", Directory: directory})
	if created.Error != "" {
		t.Fatal(created)
	}
	waitTasks(t, m, func(items []TaskView) bool { return items[0].State == "completed" })
	final := filepath.Join(directory, "finished.bin")
	requireControlSuccess(t, removeIDs(m, created.ID), []string{created.ID})
	actual, err := os.ReadFile(final)
	if err != nil || !bytes.Equal(actual, payload) {
		t.Fatal("删除修改了最终文件")
	}
	stopManager(t, m)
	// 只剩最小删除回执，正常重启不能复活任务或返回一个已不存在的成功 ID。
	reloaded, err := New(data, directory)
	if err != nil {
		t.Fatal(err)
	}
	defer stopManager(t, reloaded)
	if len(reloaded.Snapshot().Tasks) != 0 {
		t.Fatal("删除记录重启复活")
	}
	requireControlSuccess(t, removeIDs(reloaded, created.ID), []string{created.ID})
	if result := reloaded.Add(old); result.ID != "" || result.Error == "" {
		t.Fatal("重启后陈旧提交复活")
	}
}

// TestRemovalCleanupFailureAndSaveStages 逐阶段制造拒绝访问，保存失败保留待清理责任，修复后可继续同一次删除。
func TestRemovalCleanupFailureAndSaveStages(t *testing.T) {
	server := httptest.NewServer(rangeHandler(bytes.Repeat([]byte("keep-checkpoint"), 4096), make(chan struct{}), nil))
	defer server.Close()
	m, data, directory := openTestManager(t)
	defer stopManager(t, m)
	ids := addControlTasks(t, m, server.URL, directory, 1)
	if result := m.Pause(ids[0]); result.Error != "" {
		t.Fatal(result)
	}
	chunkDir := filepath.Join(data, "chunks", ids[0])
	if err := os.MkdirAll(chunkDir, 0700); err != nil {
		t.Fatal(err)
	}
	part := filepath.Join(chunkDir, "0.part")
	if err := os.WriteFile(part, []byte("prefix"), 0600); err != nil {
		t.Fatal(err)
	}
	// 意图保存失败：未取消或清理，Removing 必须回滚，原分块内容不能变化。
	lock := lockRemovalFile(t, filepath.Join(data, "tasks.json"))
	result := removeIDs(m, ids[0])
	windows.CloseHandle(lock)
	if result.Items[0].Error == "" || m.Snapshot().Tasks[0].Removing {
		t.Fatal(result)
	}
	if actual, _ := os.ReadFile(part); string(actual) != "prefix" {
		t.Fatal("意图未保存就清理了块")
	}
	// 分块拒绝删除：保留可见待清理记录，恢复和设置被拒绝，不能拿半删内容继续下载。
	lock = lockRemovalFile(t, part)
	result = removeIDs(m, ids[0])
	windows.CloseHandle(lock)
	if result.Items[0].Error == "" || !m.Snapshot().Tasks[0].Removing || m.Resume(ids[0]).Error == "" {
		t.Fatal("清理失败丢失责任")
	}
	// 在意图已落盘后锁定任务库，覆盖清理成功但最终记录删除保存失败的间隙。
	m.mu.Lock()
	_, work, _ := m.reserveRemovalLocked(ids)
	m.mu.Unlock()
	if len(work) != 1 {
		t.Fatal("未能重试删除")
	}
	lock = lockRemovalFile(t, filepath.Join(data, "tasks.json"))
	action := m.finishRemoval(work[0])
	windows.CloseHandle(lock)
	if action.Error == "" || len(m.Snapshot().Tasks) != 1 || !m.Snapshot().Tasks[0].Removing {
		t.Fatal("最终保存失败丢失记录")
	}
	if _, err := os.Stat(chunkDir); !errors.Is(err, os.ErrNotExist) {
		t.Fatal("本场景没有实际完成清理")
	}
	requireControlSuccess(t, removeIDs(m, ids[0]), ids)
}

// TestRemovalPathBoundaries 真实 Junction、陌生文件和固定目录重命名均不能扩展清理范围。
func TestRemovalPathBoundaries(t *testing.T) {
	root := t.TempDir()
	id := "1234567890abcdef1234567890abcdef"
	dir := filepath.Join(root, "chunks", id)
	outside := filepath.Join(t.TempDir(), "outside")
	if err := os.MkdirAll(outside, 0700); err != nil {
		t.Fatal(err)
	}
	sentinel := filepath.Join(outside, "0.part")
	if err := os.WriteFile(sentinel, []byte("must-keep"), 0600); err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll(filepath.Dir(dir), 0700); err != nil {
		t.Fatal(err)
	}
	// 测试只创建指向自身临时目录的 Junction；移除时使用字面链接路径，不遍历目标。
	if output, err := exec.Command("cmd", "/c", "mklink", "/J", dir, outside).CombinedOutput(); err != nil {
		t.Fatalf("创建测试 Junction：%s %v", output, err)
	}
	plan := cleanupPlan{root: root, id: id, chunks: 1}
	if err := cleanChunks(plan); err == nil {
		t.Fatal("目录链接未拒绝")
	}
	if actual, _ := os.ReadFile(sentinel); string(actual) != "must-keep" {
		t.Fatal("越界删除外部文件")
	}
	if err := os.Remove(dir); err != nil {
		t.Fatal(err)
	}
	if err := os.Mkdir(dir, 0700); err != nil {
		t.Fatal(err)
	}
	unknown := filepath.Join(dir, "final.bin")
	if err := os.WriteFile(unknown, []byte("final"), 0600); err != nil {
		t.Fatal(err)
	}
	if err := cleanChunks(plan); err == nil {
		t.Fatal("陌生文件被清理")
	}
	if err := os.Remove(unknown); err != nil {
		t.Fatal(err)
	}
	part := filepath.Join(dir, "0.part")
	if err := os.WriteFile(part, []byte("protected"), 0600); err != nil {
		t.Fatal(err)
	}
	plan.protected = []string{part}
	if err := cleanChunks(plan); err == nil {
		t.Fatal("内部目录的最终文件被清理")
	}
	plan.protected = nil
	handles, err := pinCleanupRoot(dir)
	if err != nil {
		t.Fatal(err)
	}
	err = os.Rename(dir, dir+"-moved")
	closeCleanupHandles(handles)
	if err == nil {
		t.Fatal("固定目录仍可被并发替换")
	}
	if err := cleanChunks(plan); err != nil {
		t.Fatal(err)
	}
}

// TestRemovalOldBatchReply 删除先接收条目时另一来源仍在等待，迟到回执不能返回已删除身份。
func TestRemovalOldBatchReply(t *testing.T) {
	gate := make(chan struct{})
	base := rangeHandler(bytes.Repeat([]byte("batch-reply"), 2048), nil, nil)
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path == "/late.bin" && r.Header.Get("Range") == "bytes=0-0" {
			select {
			case <-gate:
			case <-r.Context().Done():
				return
			}
		}
		base.ServeHTTP(w, r)
	}))
	defer server.Close()
	m, _, directory := openTestManager(t)
	defer stopManager(t, m)
	request := BatchAddRequest{BatchID: "remove-reply", Directory: directory, Items: []BatchItem{{Key: "first-key", URL: server.URL + "/first.bin"}, {Key: "later-key", URL: server.URL + "/late.bin"}}}
	done := make(chan BatchAddResult, 1)
	go func() { done <- m.AddBatch(request) }()
	views := waitTasks(t, m, func(items []TaskView) bool { return len(items) == 1 && items[0].State == "completed" })
	requireControlSuccess(t, removeIDs(m, views[0].ID), []string{views[0].ID})
	close(gate)
	result := <-done
	if result.Accepted != 1 || result.Items[0].ID != "" || result.Items[0].Error == "" {
		t.Fatal("迟到批次返回已删除任务", result)
	}
	result = m.AddBatch(request)
	if result.Accepted != 1 || result.Items[0].ID != "" {
		t.Fatal("旧批次重发复活删除任务")
	}
}

// TestRemovalCrashHelper 仅由本测试的独立子进程使用，在真实磁盘阶段完成后直接退出模拟掉电窗口。
func TestRemovalCrashHelper(t *testing.T) {
	stage := os.Getenv("OPENTDM_REMOVAL_CRASH_STAGE")
	if stage == "" {
		return
	}
	root := os.Getenv("OPENTDM_REMOVAL_CRASH_ROOT")
	m, err := New(filepath.Join(root, "data"), filepath.Join(root, "downloads"))
	if err != nil {
		t.Fatal(err)
	}
	id := m.Snapshot().Tasks[0].ID
	if stage == "committed" {
		requireControlSuccess(t, removeIDs(m, id), []string{id})
		os.Exit(77)
	}
	m.mu.Lock()
	_, work, _ := m.reserveRemovalLocked([]string{id})
	plan := m.cleanupPlanLocked(work[0].item)
	m.mu.Unlock()
	if stage == "cleaned" {
		if err := cleanChunks(plan); err != nil {
			t.Fatal(err)
		}
	}
	os.Exit(77)
}

// TestRemovalCrashRecovery 验证意图、分块清理、最终提交三个实际进程中断点，不自动继续下载或清理用户文件。
func TestRemovalCrashRecovery(t *testing.T) {
	for _, stage := range []string{"intent", "cleaned", "committed"} {
		t.Run(stage, func(t *testing.T) {
			var probes atomic.Int32
			base := rangeHandler(bytes.Repeat([]byte("crash-checkpoint"), 1024), make(chan struct{}), nil)
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { probes.Add(1); base.ServeHTTP(w, r) }))
			defer server.Close()
			m, data, directory := openTestManager(t)
			ids := addControlTasks(t, m, server.URL, directory, 1)
			if result := m.Pause(ids[0]); result.Error != "" {
				t.Fatal(result)
			}
			stopManager(t, m)
			before := probes.Load()
			command := exec.Command(os.Args[0], "-test.run=^TestRemovalCrashHelper$")
			command.Env = append(os.Environ(), "OPENTDM_REMOVAL_CRASH_STAGE="+stage, "OPENTDM_REMOVAL_CRASH_ROOT="+filepath.Dir(data))
			output, err := command.CombinedOutput()
			var exited *exec.ExitError
			if !errors.As(err, &exited) || exited.ExitCode() != 77 {
				t.Fatalf("崩溃夹具错误：%s %v", output, err)
			}
			reloaded, err := New(data, directory)
			if err != nil {
				t.Fatal(err)
			}
			defer stopManager(t, reloaded)
			if probes.Load() != before {
				t.Fatal("重启意外联网")
			}
			items := reloaded.Snapshot().Tasks
			if stage == "committed" {
				if len(items) != 0 {
					t.Fatal("成功删除项复活")
				}
			} else if len(items) != 1 || !items[0].Removing || items[0].Operation != "removeFailed" {
				t.Fatal("丢失待清理记录")
			}
			requireControlSuccess(t, removeIDs(reloaded, ids[0]), ids)
		})
	}
}

// TestRemovalVersionOneUpgrade 读取不写旧库；首次写入先完整备份，备份受阻时保留旧库和有效任务身份。
func TestRemovalVersionOneUpgrade(t *testing.T) {
	server := httptest.NewServer(rangeHandler(bytes.Repeat([]byte("legacy"), 4096), make(chan struct{}), nil))
	defer server.Close()
	m, data, directory := openTestManager(t)
	ids := addControlTasks(t, m, server.URL, directory, 1)
	if result := m.Pause(ids[0]); result.Error != "" {
		t.Fatal(result)
	}
	stopManager(t, m)
	filename := filepath.Join(data, "tasks.json")
	content, err := os.ReadFile(filename)
	if err != nil {
		t.Fatal(err)
	}
	var old database
	if err := json.Unmarshal(content, &old); err != nil {
		t.Fatal(err)
	}
	old.Version = 1
	content, err = json.Marshal(old)
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filename, content, 0600); err != nil {
		t.Fatal(err)
	}
	reloaded, err := New(data, directory)
	if err != nil {
		t.Fatal(err)
	}
	defer stopManager(t, reloaded)
	if actual, _ := os.ReadFile(filename); !bytes.Equal(actual, content) {
		t.Fatal("读取时擅自改写旧库")
	}
	digest := sha256.Sum256(content)
	backup := filepath.Join(data, fmt.Sprintf("tasks.v1-%x.backup.json", digest[:12]))
	if err := os.Mkdir(backup, 0700); err != nil {
		t.Fatal(err)
	}
	if result := removeIDs(reloaded, ids[0]); result.Items[0].Error == "" {
		t.Fatal("备份失败仍执行删除")
	}
	if actual, _ := os.ReadFile(filename); !bytes.Equal(actual, content) {
		t.Fatal("备份失败覆盖旧库")
	}
	if err := os.Remove(backup); err != nil {
		t.Fatal(err)
	}
	requireControlSuccess(t, removeIDs(reloaded, ids[0]), ids)
	if actual, _ := os.ReadFile(backup); !bytes.Equal(actual, content) {
		t.Fatal("备份不是完整原始旧库")
	}
}

// TestRemovalDuringMerge 真实大于缓冲区的合并过程中取消删除，结束后保留已发布结果或不完整时不发布。
func TestRemovalDuringMerge(t *testing.T) {
	payload := bytes.Repeat([]byte("merge-retention!"), 8*1024*1024)
	server := httptest.NewServer(rangeHandler(payload, nil, nil))
	defer server.Close()
	m, data, directory := openTestManager(t)
	defer stopManager(t, m)
	result := m.Add(AddRequest{Submission: "merge-removal", URL: server.URL + "/merge.bin", Directory: directory})
	if result.Error != "" {
		t.Fatal(result)
	}
	deadline := time.Now().Add(20 * time.Second)
	merging := false
	for time.Now().Before(deadline) {
		view := m.Snapshot().Tasks[0]
		if view.State == "merging" {
			merging = true
			break
		}
		if view.State == "completed" || view.State == "failed" {
			break
		}
		time.Sleep(time.Millisecond)
	}
	if !merging {
		t.Fatal("未观察到真实合并阶段")
	}
	requireControlSuccess(t, removeIDs(m, result.ID), []string{result.ID})
	if _, err := os.Stat(filepath.Join(data, "chunks", result.ID)); !errors.Is(err, os.ErrNotExist) {
		t.Fatal("合并删除遗留分块")
	}
	actual, err := os.ReadFile(filepath.Join(directory, "merge.bin"))
	if err == nil && !bytes.Equal(actual, payload) {
		t.Fatal("合并交界留下损坏最终文件")
	}
	if err != nil && !errors.Is(err, os.ErrNotExist) {
		t.Fatal(err)
	}
	partials, _ := filepath.Glob(filepath.Join(directory, ".opentdm-*.partial"))
	if len(partials) != 0 {
		t.Fatal("写入者未完成合并临时文件清理")
	}
	ctx, cancel := context.WithTimeout(context.Background(), time.Second)
	defer cancel()
	if err := m.Shutdown(ctx); err != nil {
		t.Fatal(err)
	}
}

// TestRemovalShutdownAndConflict 删除预约阻止其他状态操作；退出可保留待清理项，但不能丢失责任或悬挂写入者。
func TestRemovalShutdownAndConflict(t *testing.T) {
	server := httptest.NewServer(rangeHandler(bytes.Repeat([]byte("shutdown-delete"), 2048), make(chan struct{}), nil))
	defer server.Close()
	m, data, directory := openTestManager(t)
	defer stopManager(t, m)
	ids := addControlTasks(t, m, server.URL, directory, 3)
	// 预约阶段已经持久化，源写入仍由本轮完成通道负责停止，不能被恢复或设置入口抢占。
	m.mu.Lock()
	_, work, _ := m.reserveRemovalLocked(ids)
	m.mu.Unlock()
	if len(work) != 3 {
		t.Fatal("预约删除失败")
	}
	if m.Resume(ids[0]).Error == "" || m.Pause(ids[0]).Error == "" || m.SetConnections(ConnectionsRequest{ID: ids[0], Connections: 1}).Error == "" {
		t.Fatal("删除预约未阻止竞争")
	}
	ctx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
	defer cancel()
	// 正式入口会把整个批次登记到 workers；此处直接完成预约后先退出，模拟尚未进入清理阶段。
	if err := m.Shutdown(ctx); err != nil {
		t.Fatal(err)
	}
	for _, entry := range work {
		if result := m.finishRemoval(entry); result.Error == "" {
			t.Fatal("退出后仍开始清理")
		}
	}
	for _, task := range m.Snapshot().Tasks {
		if !task.Removing || task.Operation != "removeFailed" {
			t.Fatal("退出丢失清理责任")
		}
	}
	content, err := os.ReadFile(filepath.Join(data, "tasks.json"))
	if err != nil {
		t.Fatal(err)
	}
	var persisted database
	if err := json.Unmarshal(content, &persisted); err != nil {
		t.Fatal(err)
	}
	for _, record := range persisted.Records {
		if !record.Removing {
			t.Fatal("退出未保存待清理状态")
		}
	}
}
