package tasks

import (
	"bytes"
	"encoding/json"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"opentdm/internal/hftest"
	"opentdm/internal/huggingface"
)

// useHFSource 仅替换测试的网络依赖，凭据仍走正式 DPAPI，任务仍走公开管理器入口。
func useHFSource(m *Manager, source *hftest.Fixture) {
	m.hf.Close()
	m.hf = huggingface.New(m.vault.Read, source.Client())
}

// TestHFManagerPauseReloadAndCredentials 串联新增、暂停、重载、清除和替换凭据，验证身份与断点不丢失。
func TestHFManagerPauseReloadAndCredentials(t *testing.T) {
	source := hftest.New(t, true)
	source.HoldBody.Store(true)
	manager, data, directory := openTestManager(t)
	useHFSource(manager, source)
	if result := manager.SaveHFToken(hftest.Token); result.Error != "" {
		t.Fatal(result)
	}
	result := manager.Add(AddRequest{Submission: "hf-manager-submit", URL: hftest.Link, Directory: directory, Filename: "custom.bin"})
	if result.Error != "" {
		stopManager(t, manager)
		t.Fatal(result)
	}
	waitTasks(t, manager, func(items []TaskView) bool { return len(items) == 1 && items[0].Downloaded > 0 })
	if action := manager.Pause(result.ID); action.Error != "" {
		stopManager(t, manager)
		t.Fatal(action)
	}
	saved := manager.Snapshot().Tasks[0].Downloaded
	stopManager(t, manager)
	// 启动加载不请求模型来源，不根据当前 main 重建源身份，也不把 Token 写进任务库。
	before := len(source.Requests())
	reloaded, err := New(data, directory)
	if err != nil {
		t.Fatal(err)
	}
	defer stopManager(t, reloaded)
	useHFSource(reloaded, source)
	record := reloaded.tasks[0].record
	if len(source.Requests()) != before || record.HuggingFace == nil || record.HuggingFace.Commit != hftest.Commit || record.Meta.Filename != "custom.bin" || !strings.Contains(record.URL, "/resolve/"+hftest.Commit+"/") {
		t.Fatal("重载改变身份或联网")
	}
	if reloaded.Snapshot().Tasks[0].Downloaded != saved || !reloaded.HFTokenStatus().Configured {
		t.Fatal("断点或凭据没有恢复")
	}
	storeData, err := os.ReadFile(filepath.Join(data, "tasks.json"))
	if err != nil {
		t.Fatal(err)
	}
	if bytes.Contains(storeData, []byte(hftest.Token)) || bytes.Contains(storeData, []byte("Signature=")) {
		t.Fatal("任务库泄露凭据或短期地址")
	}
	if action := reloaded.ClearHFToken(); action.Error != "" {
		t.Fatal(action)
	}
	if status := reloaded.HFTokenStatus(); status.Configured || status.Error != "" {
		t.Fatal(status)
	}
	if action := reloaded.Resume(result.ID); action.Error == "" || !strings.Contains(action.Error, "Token") {
		t.Fatal("清除 Token 后仍使用旧身份")
	}
	if reloaded.Snapshot().Tasks[0].Downloaded != saved {
		t.Fatal("权限失败清空了断点")
	}
	// 错误值不能通过校验；替换正确值后按已固定提交完成，忽略 main 后续变化。
	if action := reloaded.SaveHFToken("hf_invalidFixture123"); action.Error != "" {
		t.Fatal(action)
	}
	if action := reloaded.Resume(result.ID); action.Error == "" {
		t.Fatal("错误 Token 被接受")
	}
	if action := reloaded.SaveHFToken(hftest.Token); action.Error != "" {
		t.Fatal(action)
	}
	source.HoldBody.Store(false)
	source.BranchMoved.Store(true)
	source.ValidatorChanged.Store(true)
	if action := reloaded.Resume(result.ID); action.Error != "" {
		t.Fatal(action)
	}
	waitTasks(t, reloaded, func(items []TaskView) bool { return items[0].State == "completed" })
	if reloaded.tasks[0].record.Meta.Validator != `"transport-validator-2"` {
		t.Fatal("同一内容恢复后没有使用新 CDN 校验器")
	}
	actual, err := os.ReadFile(filepath.Join(directory, "custom.bin"))
	if err != nil || !bytes.Equal(actual, source.Payload) {
		t.Fatal("HF 恢复后的最终文件错误")
	}
	if source.Leaked.Load() != 0 {
		t.Fatal("凭据泄露到 CDN")
	}
}

// TestHFFailureSnapshotRedaction 真实管理器失败回执、快照与复制诊断都只包含受控原因，不包含测试 Token。
func TestHFFailureSnapshotRedaction(t *testing.T) {
	source := hftest.New(t, true)
	source.HoldBody.Store(true)
	manager, data, directory := openTestManager(t)
	defer stopManager(t, manager)
	useHFSource(manager, source)
	if result := manager.SaveHFToken(hftest.Token); result.Error != "" {
		t.Fatal(result)
	}
	result := manager.Add(AddRequest{Submission: "hf-failure-submit", URL: hftest.Link, Directory: directory})
	if result.Error != "" {
		t.Fatal(result)
	}
	waitTasks(t, manager, func(items []TaskView) bool { return items[0].Downloaded > 0 })
	if action := manager.Pause(result.ID); action.Error != "" {
		t.Fatal(action)
	}
	source.HoldBody.Store(false)
	source.Forbidden.Store(true)
	if action := manager.Resume(result.ID); action.Error != "" {
		t.Fatal(action)
	}
	waitTasks(t, manager, func(items []TaskView) bool { return items[0].State == "failed" })
	diagnostic, err := manager.Diagnostic(result.ID)
	if err != nil {
		t.Fatal(err)
	}
	snapshot, _ := json.Marshal(manager.Snapshot())
	stored, err := os.ReadFile(filepath.Join(data, "tasks.json"))
	if err != nil {
		t.Fatal(err)
	}
	for _, value := range [][]byte{snapshot, stored, []byte(diagnostic)} {
		if bytes.Contains(value, []byte(hftest.Token)) || bytes.Contains(value, []byte("Signature=")) {
			t.Fatal("来源错误泄露凭据")
		}
	}
}
