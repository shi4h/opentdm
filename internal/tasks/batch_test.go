package tasks

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"
)

// batchInput 生成稳定条目身份，测试直接重用同一请求，不能用换键掩盖幂等错误。
func batchInput(raw, directory, batch string, count int) BatchAddRequest {
	request := BatchAddRequest{BatchID: batch, Directory: directory}
	for i := range count {
		request.Items = append(request.Items, BatchItem{Key: fmt.Sprintf("item-%04d", i), URL: fmt.Sprintf("%s/%s-%d.bin", raw, batch, i)})
	}
	return request
}

// TestBatchPartialReplayAndCorrection 混合输入逐项反馈；并发重复、单项修正及重启后回执不产生重复任务。
func TestBatchPartialReplayAndCorrection(t *testing.T) {
	payload := bytes.Repeat([]byte("batch-data"), 2048)
	base := rangeHandler(payload, nil, nil)
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path == "/denied.bin" {
			w.WriteHeader(403)
			return
		}
		base.ServeHTTP(w, r)
	}))
	defer server.Close()
	manager, data, directory := openTestManager(t)
	request := BatchAddRequest{BatchID: "partial-batch", Directory: directory, Items: []BatchItem{
		{Key: "item-good-a", URL: server.URL + "/a.bin"}, {Key: "item-invalid", URL: "ftp://invalid/file"}, {Key: "item-good-b", URL: server.URL + "/b.bin"}, {Key: "item-conflict", URL: server.URL + "/a.bin"}, {Key: "item-denied", URL: server.URL + "/denied.bin?token=fixture-secret"},
	}}
	responses := make(chan BatchAddResult, 8)
	var callers sync.WaitGroup
	for range 8 {
		callers.Go(func() { responses <- manager.AddBatch(request) })
	}
	callers.Wait()
	close(responses)
	accepted := map[string]string{}
	for response := range responses {
		if response.Error != "" || response.Accepted != 2 || response.Rejected != 3 || len(response.Items) != 5 {
			stopManager(t, manager)
			t.Fatalf("部分回执错误：%+v", response)
		}
		for index, item := range response.Items {
			if item.Key != request.Items[index].Key || item.Index != index {
				t.Fatal("回执顺序或身份错误")
			}
			if item.ID != "" {
				if previous := accepted[item.Key]; previous != "" && previous != item.ID {
					t.Fatal("重复创建")
				}
				accepted[item.Key] = item.ID
			}
		}
		encoded, _ := json.Marshal(response)
		if bytes.Contains(encoded, []byte("fixture-secret")) || bytes.Contains(encoded, []byte(server.URL)) {
			t.Fatal("批量回执泄露链接")
		}
	}
	if len(manager.Snapshot().Tasks) != 2 {
		stopManager(t, manager)
		t.Fatal("批次重发生成了额外任务")
	}
	// 未接收条目可沿原键修正链接与文件名；其余成功项不重复提交。
	correction := BatchAddRequest{BatchID: request.BatchID, Directory: directory, Items: []BatchItem{{Key: "item-invalid", URL: server.URL + "/fixed.bin", Filename: "renamed.bin"}}}
	fixed := manager.AddBatch(correction)
	if fixed.Accepted != 1 || fixed.Items[0].Filename != "renamed.bin" {
		stopManager(t, manager)
		t.Fatal(fixed)
	}
	accepted["item-invalid"] = fixed.Items[0].ID
	waitTasks(t, manager, func(items []TaskView) bool {
		if len(items) != 3 {
			return false
		}
		for _, item := range items {
			if item.State != "completed" {
				return false
			}
		}
		return true
	})
	actual, err := os.ReadFile(filepath.Join(directory, "renamed.bin"))
	if err != nil || !bytes.Equal(actual, payload) {
		stopManager(t, manager)
		t.Fatal("单项修正内容错误")
	}
	stopManager(t, manager)
	server.Close()
	reloaded, err := New(data, directory)
	if err != nil {
		t.Fatal(err)
	}
	defer stopManager(t, reloaded)
	// 关闭来源后复用已接收的原请求，证明恢复回执不需要再次联网。
	replay := BatchAddRequest{BatchID: request.BatchID, Directory: directory, Items: append([]BatchItem(nil), correction.Items...)}
	for _, item := range request.Items {
		if accepted[item.Key] != "" && item.Key != "item-invalid" {
			replay.Items = append(replay.Items, item)
		}
	}
	response := reloaded.AddBatch(replay)
	if response.Accepted != 3 || len(reloaded.Snapshot().Tasks) != 3 {
		t.Fatal("重启幂等失败")
	}
	for _, item := range response.Items {
		if accepted[item.Key] != item.ID {
			t.Fatal("重启改变任务身份")
		}
	}
	ctx, cancel := context.WithTimeout(context.Background(), time.Second)
	defer cancel()
	if err := reloaded.Shutdown(ctx); err != nil {
		t.Fatal(err)
	}
	if response := reloaded.AddBatch(replay); response.Accepted != 3 {
		t.Fatal("退出期间伪报已接收任务")
	}
}

// TestBatchAndSingleSharePreparationLimit 多个批次和单项入口同时提交时，实际探测峰值仍为四。
func TestBatchAndSingleSharePreparationLimit(t *testing.T) {
	gate, entered := make(chan struct{}), make(chan struct{})
	var active, peak, requests atomic.Int32
	base := rangeHandler(bytes.Repeat([]byte("bounded"), 4096), nil, nil)
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Header.Get("Range") == "bytes=0-0" {
			current := active.Add(1)
			defer active.Add(-1)
			for old := peak.Load(); current > old && !peak.CompareAndSwap(old, current); old = peak.Load() {
			}
			if requests.Add(1) == 4 {
				close(entered)
			}
			select {
			case <-gate:
			case <-r.Context().Done():
				return
			}
		}
		base.ServeHTTP(w, r)
	}))
	defer server.Close()
	manager, _, directory := openTestManager(t)
	defer stopManager(t, manager)
	batches := make(chan BatchAddResult, 2)
	singles := make(chan AddResult, 3)
	for _, name := range []string{"first-batch", "second-batch"} {
		request := batchInput(server.URL, directory, name, 12)
		go func() { batches <- manager.AddBatch(request) }()
	}
	for index := range 3 {
		go func() {
			singles <- manager.Add(AddRequest{Submission: fmt.Sprintf("single-%02d", index), URL: fmt.Sprintf("%s/single-%d.bin", server.URL, index), Directory: directory})
		}()
	}
	select {
	case <-entered:
	case <-time.After(2 * time.Second):
		t.Fatal("未进入四路探测")
	}
	if requests.Load() != 4 || !manager.Busy() {
		t.Fatal("准备额度没有限制或批次未计入活动")
	}
	close(gate)
	for range 2 {
		if result := <-batches; result.Accepted != 12 {
			t.Fatal(result)
		}
	}
	for range 3 {
		if result := <-singles; result.Error != "" {
			t.Fatal(result)
		}
	}
	if peak.Load() != 4 || len(manager.Snapshot().Tasks) != 27 {
		t.Fatalf("实际探测峰值=%d，任务=%d", peak.Load(), len(manager.Snapshot().Tasks))
	}
}

// TestBatchShutdownKeepsAccepted 保存退出会取消在途探测，未派发条目不联网，已接收记录保留。
func TestBatchShutdownKeepsAccepted(t *testing.T) {
	base := rangeHandler(bytes.Repeat([]byte("shutdown"), 1024), nil, nil)
	var delayed atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Header.Get("Range") == "bytes=0-0" && !strings.HasSuffix(r.URL.Path, "-0.bin") {
			delayed.Add(1)
			<-r.Context().Done()
			return
		}
		base.ServeHTTP(w, r)
	}))
	defer server.Close()
	manager, _, directory := openTestManager(t)
	defer stopManager(t, manager)
	done := make(chan BatchAddResult, 1)
	go func() { done <- manager.AddBatch(batchInput(server.URL, directory, "shutdown-batch", 30)) }()
	waitTasks(t, manager, func(items []TaskView) bool { return len(items) == 1 && delayed.Load() > 0 })
	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancel()
	if err := manager.Shutdown(ctx); err != nil {
		t.Fatal(err)
	}
	result := <-done
	if result.Accepted != 1 || result.Rejected != 29 || len(manager.Snapshot().Tasks) != 1 || manager.Busy() {
		t.Fatal("退出丢失接收事实或留下批次工作")
	}
	if delayed.Load() > 4 {
		t.Fatal("退出后继续派发探测")
	}
}

// TestBatchEnvelopeAndStorageFailure 信封错误不产生副作用；中途保存失败只拒绝尚未创建的条目。
func TestBatchEnvelopeAndStorageFailure(t *testing.T) {
	gate := make(chan struct{})
	base := rangeHandler(bytes.Repeat([]byte("saved"), 1024), nil, nil)
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Header.Get("Range") == "bytes=0-0" && !strings.HasSuffix(r.URL.Path, "-0.bin") {
			select {
			case <-gate:
			case <-r.Context().Done():
				return
			}
		}
		base.ServeHTTP(w, r)
	}))
	defer server.Close()
	manager, _, directory := openTestManager(t)
	defer stopManager(t, manager)
	bad := batchInput(server.URL, directory, "bad-batch", 2)
	bad.Items[1].Key = bad.Items[0].Key
	if result := manager.AddBatch(bad); result.Error == "" || len(manager.Snapshot().Tasks) != 0 {
		t.Fatal("重复条目标识产生副作用")
	}
	bad = batchInput(server.URL, directory, "large-batch", 101)
	if result := manager.AddBatch(bad); result.Error == "" {
		t.Fatal("超量批次未拒绝")
	}
	bad = batchInput(server.URL, directory, "byte-limit", 1)
	bad.Items[0].URL = strings.Repeat("x", MaxBatchBytes+1)
	if result := manager.AddBatch(bad); result.Error == "" {
		t.Fatal("超长信封未拒绝")
	}
	done := make(chan BatchAddResult, 1)
	go func() { done <- manager.AddBatch(batchInput(server.URL, directory, "storage-batch", 4)) }()
	waitTasks(t, manager, func(items []TaskView) bool { return len(items) == 1 && items[0].State == "completed" })
	manager.mu.Lock()
	original := manager.store.directory
	manager.store.directory = filepath.Join(original, "missing")
	manager.mu.Unlock()
	close(gate)
	result := <-done
	manager.mu.Lock()
	manager.store.directory = original
	manager.mu.Unlock()
	if result.Accepted != 1 || result.Rejected != 3 || len(manager.Snapshot().Tasks) != 1 {
		t.Fatal("保存失败伪报接收或撤销已有成功")
	}
	for _, row := range result.Items[1:] {
		if row.ID != "" || row.Error == "" {
			t.Fatal("未保存条目回执错误")
		}
	}
}

// TestBatchCapacityAndInFlightReplay 不同批次有数量上限，但同一在途请求仍可等待原回执，不被当成新批次拒绝。
func TestBatchCapacityAndInFlightReplay(t *testing.T) {
	gate, entered := make(chan struct{}), make(chan struct{})
	var probes atomic.Int32
	base := rangeHandler(bytes.Repeat([]byte("capacity"), 1024), nil, nil)
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Header.Get("Range") == "bytes=0-0" {
			if probes.Add(1) == 4 {
				close(entered)
			}
			select {
			case <-gate:
			case <-r.Context().Done():
				return
			}
		}
		base.ServeHTTP(w, r)
	}))
	defer server.Close()
	manager, _, directory := openTestManager(t)
	defer stopManager(t, manager)
	type answer struct {
		index  int
		result BatchAddResult
	}
	answers := make(chan answer, 4)
	requests := make([]BatchAddRequest, 4)
	for index := range 4 {
		requests[index] = batchInput(server.URL, directory, fmt.Sprintf("batch-%04d", index), 1)
		go func() { answers <- answer{index: index, result: manager.AddBatch(requests[index])} }()
	}
	select {
	case <-entered:
	case <-time.After(2 * time.Second):
		t.Fatal("批次未进入准备阶段")
	}
	if result := manager.AddBatch(batchInput(server.URL, directory, "extra-batch", 1)); result.Error == "" {
		t.Fatal("超量在途批次被接受")
	}
	replay := make(chan BatchAddResult, 1)
	go func() { replay <- manager.AddBatch(requests[0]) }()
	close(gate)
	var original string
	for range 4 {
		value := <-answers
		if value.result.Accepted != 1 {
			t.Fatal(value.result)
		}
		if value.index == 0 {
			original = value.result.Items[0].ID
		}
	}
	value := <-replay
	if value.Accepted != 1 || value.Items[0].ID != original || len(manager.Snapshot().Tasks) != 4 {
		t.Fatal("在途重发没有复用任务")
	}
}

// TestBatchItemLimitIsLocal 单条超长链接只拒绝该条目，不让它影响同批的有效输入。
func TestBatchItemLimitIsLocal(t *testing.T) {
	server := httptest.NewServer(rangeHandler(bytes.Repeat([]byte("local-limit"), 1024), nil, nil))
	defer server.Close()
	manager, _, directory := openTestManager(t)
	defer stopManager(t, manager)
	request := batchInput(server.URL, directory, "item-size-batch", 2)
	request.Items[0].URL = server.URL + "/" + strings.Repeat("x", MaxBatchURLBytes)
	result := manager.AddBatch(request)
	if result.Error != "" || result.Accepted != 1 || result.Items[0].Field != "url" || result.Items[1].ID == "" {
		t.Fatal("单条输入边界错误地影响整批")
	}
}
