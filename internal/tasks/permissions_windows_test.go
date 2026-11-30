package tasks

import (
	"bytes"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"

	"golang.org/x/sys/windows"
)

// denyTestDirectoryWrite 仅限制本测试新建目录的创建文件权限，返回幂等恢复函数并注册自动清理。
func denyTestDirectoryWrite(t *testing.T, directory string) func() {
	t.Helper()
	user, err := windows.GetCurrentProcessToken().GetTokenUser()
	if err != nil {
		t.Fatal(err)
	}
	sid := "*" + user.User.Sid.String()
	// WD 对目录表示创建文件；不拒绝删除或修改 ACL，确保失败路径仍能恢复并清理临时目录。
	output, err := exec.Command("icacls.exe", directory, "/deny", sid+":(WD)").CombinedOutput()
	if err != nil {
		t.Fatalf("设置测试目录权限：%v %s", err, output)
	}
	restored := false
	restore := func() {
		if restored {
			return
		}
		output, err := exec.Command("icacls.exe", directory, "/remove:d", sid).CombinedOutput()
		if err != nil {
			t.Errorf("恢复测试目录权限：%v %s", err, output)
			return
		}
		restored = true
	}
	t.Cleanup(restore)
	return restore
}

// TestUnwritableDirectoryRejectsAdd 用真实 Windows ACL 验证试写失败，不用只读标志模拟目录权限。
func TestUnwritableDirectoryRejectsAdd(t *testing.T) {
	m, _, directory := openTestManager(t)
	defer stopManager(t, m)
	server := httptest.NewServer(rangeHandler([]byte("权限校验"), nil, nil))
	defer server.Close()
	restore := denyTestDirectoryWrite(t, directory)
	defer restore()
	// 确认宿主确实拒绝创建文件；否则不能把一项没有真正施加权限的测试算作通过。
	if file, err := os.CreateTemp(directory, "permission-probe"); err == nil {
		file.Close()
		t.Fatal("测试目录仍可写")
	}
	result := m.Add(AddRequest{Submission: "permission-add", URL: server.URL + "/file.bin", Directory: directory})
	if result.ID != "" || result.Field != "directory" || !strings.Contains(result.Error, "不可写") {
		t.Fatalf("目录权限错误不明确：%+v", result)
	}
	if len(m.Snapshot().Tasks) != 0 {
		t.Fatal("无权限目录仍创建了任务")
	}
}

// TestMergePermissionFailureRecovers 模拟下载期间目标目录权限变化，验证失败保留完整块，修复后同任务重试成功。
func TestMergePermissionFailureRecovers(t *testing.T) {
	gate := make(chan struct{})
	payload := bytes.Repeat([]byte("真实目录权限恢复"), 8192)
	server := httptest.NewServer(rangeHandler(payload, gate, nil))
	defer server.Close()
	m, _, directory := openTestManager(t)
	defer stopManager(t, m)
	result := m.Add(AddRequest{Submission: "permission-merge", URL: server.URL + "/file.bin", Directory: directory})
	if result.Error != "" {
		t.Fatal(result)
	}
	// 正式新增校验已通过，再拒绝目标目录写入；分块位于独立存储目录，仍可真实完成传输。
	restore := denyTestDirectoryWrite(t, directory)
	defer restore()
	close(gate)
	failed := waitTasks(t, m, func(items []TaskView) bool { return items[0].State == "failed" })[0]
	if !strings.Contains(failed.Error, "创建合并文件") || failed.Downloaded != int64(len(payload)) {
		t.Fatalf("合并失败事实不正确：%+v", failed)
	}
	if _, err := os.Stat(filepath.Join(directory, "file.bin")); !os.IsNotExist(err) {
		t.Fatal("失败时发布了文件")
	}
	// 权限恢复不新增记录；原任务保留全部下载字节，最终文件必须与源内容一致。
	restore()
	if retry := m.Retry(result.ID); retry.Error != "" {
		t.Fatal(retry)
	}
	waitTasks(t, m, func(items []TaskView) bool { return len(items) == 1 && items[0].State == "completed" })
	actual, err := os.ReadFile(filepath.Join(directory, "file.bin"))
	if err != nil || !bytes.Equal(actual, payload) {
		t.Fatal("权限恢复后最终文件不正确")
	}
}
