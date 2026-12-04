package tasks

import (
	"bytes"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"opentdm/internal/hftest"
	"opentdm/internal/huggingface"
	"opentdm/internal/requestlimit"
	"opentdm/internal/transfer"
)

type acceptanceTransport struct {
	normalHost string
	normal, hf http.RoundTripper
}

// RoundTrip 只替换测试网络依赖；普通源和 HF 仍在同一外层额度限制内，逻辑认证域不变。
func (r acceptanceTransport) RoundTrip(request *http.Request) (*http.Response, error) {
	if request.URL.Host == r.normalHost {
		return r.normal.RoundTrip(request)
	}
	return r.hf.RoundTrip(request)
}

// useAcceptanceSources 将普通 HTTP 与受控 HF 组合，不读取真实 Token，也不修改生产网络配置。
func useAcceptanceSources(m *Manager, normal *httptest.Server, hf *hftest.Fixture) {
	m.engine.Close()
	m.hf.Close()
	transport := acceptanceTransport{normalHost: strings.TrimPrefix(normal.URL, "http://"), normal: normal.Client().Transport, hf: hf.Client().Transport}
	client := &http.Client{Transport: requestlimit.New(requestlimit.DefaultConfig).Wrap(transport)}
	m.engine = transfer.NewWithClient(client)
	m.hf = huggingface.New(m.vault.Read, client)
}

// TestAcceptanceHFOrdinaryBatchLifecycle 联合验证凭据、混合新增、并发变更、重启、部分恢复、过期刷新与删除回执。
func TestAcceptanceHFOrdinaryBatchLifecycle(t *testing.T) {
	hf := hftest.New(t, true)
	hf.HoldBody.Store(true)
	payload := bytes.Repeat([]byte("ordinary-combined"), 4096)
	gate := make(chan struct{})
	normal := httptest.NewServer(rangeHandler(payload, gate, nil))
	defer normal.Close()
	m, data, directory := openTestManager(t)
	useAcceptanceSources(m, normal, hf)
	if result := m.SaveHFToken(hftest.Token); result.Error != "" {
		t.Fatal(result)
	}
	connections := 16
	request := BatchAddRequest{BatchID: "integrated-batch", Directory: directory, Connections: &connections, Items: []BatchItem{
		{Key: "hf-first-key", URL: hftest.Link, Filename: "hf-first.bin"}, {Key: "hf-second-key", URL: hftest.Link, Filename: "hf-second.bin"},
		{Key: "ordinary-key", URL: normal.URL + "/ordinary.bin"}, {Key: "invalid-key", URL: "invalid"},
	}}
	added := m.AddBatch(request)
	if added.Accepted != 3 || added.Rejected != 1 {
		t.Fatal(added)
	}
	ids := []string{added.Items[0].ID, added.Items[1].ID, added.Items[2].ID}
	waitTasks(t, m, func(items []TaskView) bool {
		for _, item := range items {
			if item.ID != ids[2] && item.Downloaded == 0 {
				return false
			}
		}
		return true
	})
	requireControlSuccess(t, m.ControlBatch(BatchControlRequest{Action: "Pause", IDs: ids}), ids)
	if result := m.SetConnections(ConnectionsRequest{ID: ids[0], Connections: 32}); result.Error != "" {
		t.Fatal(result)
	}
	if result := m.SetConnections(ConnectionsRequest{ID: ids[2], Connections: 1}); result.Error != "" {
		t.Fatal(result)
	}
	before := m.Snapshot()
	stopManager(t, m)
	reloaded, err := New(data, directory)
	if err != nil {
		t.Fatal(err)
	}
	useAcceptanceSources(reloaded, normal, hf)
	defer stopManager(t, reloaded)
	for _, old := range before.Tasks {
		current := reloaded.Details(old.ID)
		if current == nil || current.Downloaded != old.Downloaded || current.Connections != old.Connections {
			t.Fatal("组合重启丢失身份、断点或并发")
		}
	}
	// 清除凭据只影响受控 HF 项，普通源仍可恢复；部分失败不能回滚其他任务。
	if result := reloaded.ClearHFToken(); result.Error != "" {
		t.Fatal(result)
	}
	partial := reloaded.ControlBatch(BatchControlRequest{Action: "Resume", IDs: ids})
	if partial.Items[0].Error == "" || partial.Items[1].Error == "" || partial.Items[2].Error != "" {
		t.Fatal(partial)
	}
	if result := reloaded.SaveHFToken(hftest.Token); result.Error != "" {
		t.Fatal(result)
	}
	hf.HoldBody.Store(false)
	hf.Expire.Store(true)
	close(gate)
	requireControlSuccess(t, reloaded.ControlBatch(BatchControlRequest{Action: "Resume", IDs: ids[:2]}), ids[:2])
	waitTasks(t, reloaded, func(items []TaskView) bool {
		for _, item := range items {
			if item.State != "completed" {
				return false
			}
		}
		return true
	})
	for _, name := range []string{"hf-first.bin", "hf-second.bin", "ordinary.bin"} {
		actual, err := os.ReadFile(filepath.Join(directory, name))
		expected := hf.Payload
		if name == "ordinary.bin" {
			expected = payload
		}
		if err != nil || !bytes.Equal(actual, expected) {
			t.Fatal("组合下载文件内容错误")
		}
	}
	if hf.Leaked.Load() != 0 || hf.ExpiredRequests.Load() == 0 {
		t.Fatal("凭据隔离或过期恢复未验证")
	}
	requireControlSuccess(t, removeIDs(reloaded, ids...), ids)
	if replay := reloaded.AddBatch(request); replay.Accepted != 0 || len(reloaded.Snapshot().Tasks) != 0 {
		t.Fatal("组合删除后陈旧批次复活")
	}
	for _, name := range []string{"hf-first.bin", "hf-second.bin", "ordinary.bin"} {
		if _, err := os.Stat(filepath.Join(directory, name)); err != nil {
			t.Fatal("删除丢失最终文件")
		}
	}
}
