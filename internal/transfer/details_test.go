package transfer

import (
	"bytes"
	"context"
	"errors"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"testing"
	"time"
)

// TestDetailsBeforePublish 验证所有块下载完整仍必须经过合并，详情不能把块完成等同于最终文件存在。
func TestDetailsBeforePublish(t *testing.T) {
	payload := bytes.Repeat([]byte("合并前的真实分块"), 4096)
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		http.ServeContent(w, r, "merge.bin", time.Unix(1, 0), bytes.NewReader(payload))
	}))
	defer server.Close()
	engine := New()
	defer engine.Close()
	meta, err := engine.Probe(context.Background(), server.URL+"/merge.bin")
	if err != nil {
		t.Fatal(err)
	}
	job := newTestJob(t, server.URL, meta)
	merging := false
	job.Merging = func() {
		merging = true
		view := job.Progress.Details()
		// 此时所有分块都已同步，但最终文件尚未发布；确认不存在虚假“文件完成”。
		if view.Downloaded != int64(len(payload)) || view.Retry.Waiting != 0 {
			t.Fatal("合并前总量错误")
		}
		for _, chunk := range view.Chunks {
			if !chunk.Complete || chunk.State != "complete" {
				t.Fatal("合并前工作状态未清理")
			}
		}
		if _, err := os.Stat(filepath.Join(job.Directory, job.Filename)); !errors.Is(err, os.ErrNotExist) {
			t.Fatalf("提前发布文件：%v", err)
		}
	}
	if err := engine.Run(context.Background(), job); err != nil {
		t.Fatal(err)
	}
	if !merging {
		t.Fatal("未进入真实合并阶段")
	}
	checkFile(t, job, payload)
}
