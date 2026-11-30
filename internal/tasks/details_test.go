package tasks

import (
	"fmt"
	"net/http/httptest"
	"os"
	"path/filepath"
	"testing"
	"time"
)

// waitDetails 等待公开详情满足条件，并在每次并发采样时核对区间连续及整体字节合计。
func waitDetails(t *testing.T, m *Manager, id string, condition func(*DetailView) bool) *DetailView {
	t.Helper()
	deadline := time.Now().Add(5 * time.Second)
	for time.Now().Before(deadline) {
		view := m.Details(id)
		if view == nil {
			t.Fatal("详情任务丢失")
		}
		var end, downloaded int64
		// 详情必须是自洽快照，不能把下一时刻总进度拼到上一时刻的分块表。
		for _, chunk := range view.Chunks {
			if chunk.Start != end || chunk.Downloaded < 0 || chunk.Downloaded > chunk.End-chunk.Start+1 {
				t.Fatalf("区间错误：%+v", chunk)
			}
			end, downloaded = chunk.End+1, downloaded+chunk.Downloaded
		}
		if end != view.Size || downloaded != view.Downloaded {
			t.Fatalf("快照不一致：%+v", view)
		}
		if condition(view) {
			return view
		}
		time.Sleep(time.Millisecond)
	}
	t.Fatalf("详情未进入预期状态：%+v", m.Details(id))
	return nil
}

// TestDetailsPauseReloadAndComplete 用真实前缀和磁盘长度核对分块，覆盖 Range 与单块降级的恢复显示。
func TestDetailsPauseReloadAndComplete(t *testing.T) {
	for _, ranges := range []bool{true, false} {
		t.Run(fmt.Sprint(ranges), func(t *testing.T) {
			source, server := newResumeSource(t, ranges)
			m, data, directory := openTestManager(t)
			defer func() { stopManager(t, m) }()
			id := addPartial(t, m, server.URL, directory)
			count, active := 1, 1
			if ranges {
				count, active = 32, 8
			}
			view := waitDetails(t, m, id, func(view *DetailView) bool { return view.Downloaded == int64(active*1024) })
			if len(view.Chunks) != count {
				t.Fatalf("实际块数错误：%d", len(view.Chunks))
			}
			working := 0
			for _, chunk := range view.Chunks {
				if chunk.State == "transferring" {
					working++
				}
			}
			if working != active {
				t.Fatalf("工作块数错误：%d", working)
			}
			// 返回切片不能与下载器共享可变存储；篡改一个消费端快照不得影响后续读取。
			view.Chunks[0].Downloaded = -1
			if m.Details(id).Chunks[0].Downloaded < 0 {
				t.Fatal("详情不是独立副本")
			}
			if result := m.Pause(id); result.Error != "" {
				t.Fatal(result)
			}
			paused := waitDetails(t, m, id, func(view *DetailView) bool { return view.State == "paused" })
			for index, chunk := range paused.Chunks {
				if chunk.State != "paused" {
					t.Fatalf("停止后残留运行状态：%+v", chunk)
				}
				info, err := os.Stat(filepath.Join(data, "chunks", id, fmt.Sprintf("%d.part", index)))
				if chunk.Downloaded > 0 && (err != nil || info.Size() != chunk.Downloaded) {
					t.Fatalf("显示字节与磁盘不符：%v", err)
				}
			}
			// 重启保留字节事实但不恢复工作线程；随后真实继续并核对最终文件。
			stopManager(t, m)
			var err error
			m, err = New(data, directory)
			if err != nil {
				t.Fatal(err)
			}
			reloaded := m.Details(id)
			if reloaded.Downloaded != paused.Downloaded || reloaded.Retry.Waiting != 0 {
				t.Fatal("重启详情不正确")
			}
			source.release()
			if result := m.Resume(id); result.Error != "" {
				t.Fatal(result)
			}
			completed := waitDetails(t, m, id, func(view *DetailView) bool { return view.State == "completed" })
			for _, chunk := range completed.Chunks {
				if !chunk.Complete || chunk.State != "complete" {
					t.Fatal("完成后仍有等待块")
				}
			}
			checkCompleted(t, m, directory, source.payload)
		})
	}
}

// TestDetailsSmallAndMissing 小文件仅有七个真实单字节块；未知身份返回空态，不回退到其他任务。
func TestDetailsSmallAndMissing(t *testing.T) {
	m, _, directory := openTestManager(t)
	defer stopManager(t, m)
	server := httptest.NewServer(rangeHandler([]byte("1234567"), nil, nil))
	defer server.Close()
	result := m.Add(AddRequest{Submission: "small-details", URL: server.URL + "/small.bin", Directory: directory})
	if result.Error != "" {
		t.Fatal(result)
	}
	view := waitDetails(t, m, result.ID, func(view *DetailView) bool { return view.State == "completed" })
	if len(view.Chunks) != 7 || m.Details("missing") != nil {
		t.Fatal("小文件块数或空态错误")
	}
	for _, chunk := range view.Chunks {
		if chunk.End != chunk.Start || chunk.Downloaded != 1 {
			t.Fatal("小文件区间被伪造")
		}
	}
}

// TestDetailsRetryAndFailure 观察真实 503 退避和最终失败；只有报错块失败，其他已停止块不能伪报传输中。
func TestDetailsRetryAndFailure(t *testing.T) {
	_, server := newFailureSource(t, true)
	m, _, directory := openTestManager(t)
	defer stopManager(t, m)
	m.engine.RetryDelay = 40 * time.Millisecond
	result := m.Add(AddRequest{Submission: "retry-details", URL: server.URL + "/retry.bin", Directory: directory})
	if result.Error != "" {
		t.Fatal(result)
	}
	waitDetails(t, m, result.ID, func(view *DetailView) bool {
		waiting := 0
		for _, chunk := range view.Chunks {
			if chunk.State == "retrying" {
				waiting++
			}
		}
		if waiting != view.Retry.Waiting {
			t.Fatal("分块退避与摘要不一致")
		}
		return waiting > 0
	})
	failed := waitDetails(t, m, result.ID, func(view *DetailView) bool { return view.State == "failed" })
	for index, chunk := range failed.Chunks {
		expected := "stopped"
		if index+1 == failed.ErrorChunk {
			expected = "failed"
		}
		if chunk.State != expected {
			t.Fatalf("失败块状态错误：%+v", chunk)
		}
	}
}
