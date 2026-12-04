package huggingface

import (
	"bytes"
	"context"
	"errors"
	"net/http"
	"net/http/cookiejar"
	"net/url"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"opentdm/internal/hftest"
	"opentdm/internal/transfer"
)

// sourceJob 用正式分块、合并与来源请求形成完整测试路径，不使用 V1-02 的回环适配桥。
func sourceJob(t *testing.T, client *Client, identity Identity, meta transfer.Metadata) transfer.Job {
	t.Helper()
	directory := t.TempDir()
	return transfer.Job{ID: "hf-test", URL: identity.URL(), Directory: directory, Filename: meta.Filename, ChunkDirectory: filepath.Join(directory, "chunks"), Meta: meta, Progress: transfer.NewProgress(meta), Source: client.Open(identity), ExpectedSHA256: identity.SHA256()}
}

// TestProductionSourceRefresh 验证真实适配对每个 Range 取地址，八路失效只校验一次内容身份。
func TestProductionSourceRefresh(t *testing.T) {
	f := hftest.New(t, true)
	httpClient := f.Client()
	jar, _ := cookiejar.New(nil)
	cdn, _ := url.Parse("https://cdn.fixture.invalid")
	jar.SetCookies(cdn, []*http.Cookie{{Name: "fixture-auth", Value: hftest.Token}})
	httpClient.Jar = jar
	client := New(func() (string, error) { return hftest.Token, nil }, httpClient)
	defer client.Close()
	engine := transfer.New()
	defer engine.Close()
	identity, meta, err := client.Prepare(context.Background(), hftest.Link, engine)
	if err != nil {
		t.Fatal(err)
	}
	if identity.Commit != hftest.Commit || identity.OIDKind != "lfs-sha256" || meta.Validator != `"transport-validator"` {
		t.Fatal("混淆了稳定身份和传输验证器")
	}
	job := sourceJob(t, client, *identity, meta)
	chunks := job.Progress.Snapshot()
	chunks[0].Downloaded = 4
	if err := os.MkdirAll(job.ChunkDirectory, 0700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(job.ChunkDirectory, "0.part"), f.Payload[:4], 0600); err != nil {
		t.Fatal(err)
	}
	job.Progress = transfer.RestoreProgress(chunks)
	f.Expire.Store(true)
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	if err := engine.Run(ctx, job); err != nil {
		t.Fatal(err)
	}
	actual, err := os.ReadFile(filepath.Join(job.Directory, job.Filename))
	if err != nil || !bytes.Equal(actual, f.Payload) {
		t.Fatal("刷新后最终内容错误")
	}
	if f.API.Load() != 2 || f.ExpiredRequests.Load() != 8 || f.Leaked.Load() != 0 {
		t.Fatalf("请求边界错误：API=%d 失效=%d 泄露=%d", f.API.Load(), f.ExpiredRequests.Load(), f.Leaked.Load())
	}
	for _, req := range f.Requests() {
		if req.Host == "cdn.fixture.invalid" && strings.HasPrefix(req.Range, "bytes=0-") && req.Range != "bytes=0-0" {
			t.Fatal("没有复用已有前缀")
		}
	}
}

// TestIdentityAndPermissionFailures 不存在可用凭据或固定身份变化时保留明确原因，不回显假 Token。
func TestIdentityAndPermissionFailures(t *testing.T) {
	f := hftest.New(t, true)
	engine := transfer.New()
	defer engine.Close()
	client := New(nil, f.Client())
	defer client.Close()
	_, _, err := client.Prepare(context.Background(), hftest.Link, engine)
	if err == nil || !strings.Contains(err.Error(), "Token") || strings.Contains(err.Error(), hftest.Token) {
		t.Fatal("匿名权限错误不明确")
	}
	invalid := New(func() (string, error) { return "hf_invalidFixture123", nil }, f.Client())
	defer invalid.Close()
	if _, _, err := invalid.Prepare(context.Background(), hftest.Link, engine); err == nil || !strings.Contains(err.Error(), "无效或已失效") {
		t.Fatal("错误 Token 未与匿名访问区分")
	}
	client = New(func() (string, error) { return hftest.Token, nil }, f.Client())
	defer client.Close()
	identity, _, err := client.Prepare(context.Background(), hftest.Link, engine)
	if err != nil {
		t.Fatal(err)
	}
	f.BranchMoved.Store(true)
	if _, err := client.Revalidate(context.Background(), *identity, engine); err != nil {
		t.Fatal("恢复错误追随了新的 main")
	}
	f.Changed.Store(true)
	if _, err := client.Revalidate(context.Background(), *identity, engine); err == nil {
		t.Fatal("接受了变化的固定身份")
	}
	f.Changed.Store(false)
	f.Denied.Store(true)
	if _, err := client.Revalidate(context.Background(), *identity, engine); err == nil || !strings.Contains(err.Error(), "权限") {
		t.Fatal("权限撤销未反馈")
	}
}

// TestRefreshCancellation 取消同时结束刷新请求和其他分块的等待，不把后台解析遗留到任务退出后。
func TestRefreshCancellation(t *testing.T) {
	f := hftest.New(t, false)
	client := New(nil, f.Client())
	defer client.Close()
	engine := transfer.New()
	defer engine.Close()
	id, meta, err := client.Prepare(context.Background(), hftest.Link, engine)
	if err != nil {
		t.Fatal(err)
	}
	f.Expire.Store(true)
	f.HoldRefresh.Store(true)
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	done := make(chan error, 1)
	go func() { done <- engine.Run(ctx, sourceJob(t, client, *id, meta)) }()
	select {
	case <-f.RefreshEntered:
	case <-time.After(3 * time.Second):
		t.Fatal("没有进入刷新")
	}
	cancel()
	select {
	case err := <-done:
		if !errors.Is(err, context.Canceled) {
			t.Fatalf("取消语义错误：%v", err)
		}
	case <-time.After(time.Second):
		t.Fatal("刷新取消未结束")
	}
}

// TestFresh403AndContentHash 未过期拒绝不刷新，错误内容即使长度正确也不得发布最终文件。
func TestFresh403AndContentHash(t *testing.T) {
	for _, corrupt := range []bool{false, true} {
		f := hftest.New(t, false)
		client := New(nil, f.Client())
		defer client.Close()
		engine := transfer.New()
		defer engine.Close()
		id, meta, err := client.Prepare(context.Background(), hftest.Link, engine)
		if err != nil {
			t.Fatal(err)
		}
		if corrupt {
			f.Corrupt.Store(true)
		} else {
			f.Forbidden.Store(true)
		}
		job := sourceJob(t, client, *id, meta)
		err = engine.Run(context.Background(), job)
		if err == nil {
			t.Fatal("错误响应产生了成功任务")
		}
		if corrupt && !strings.Contains(err.Error(), "SHA-256") {
			t.Fatalf("没有到达完整性校验：%v", err)
		}
		if !corrupt && (!strings.Contains(err.Error(), "数据地址被拒绝") || strings.Contains(err.Error(), "账号没有")) {
			t.Fatal("CDN 拒绝被误报为账户权限")
		}
		if f.API.Load() != 1 {
			t.Fatal("普通拒绝或内容错误触发了刷新风暴")
		}
		if _, err := os.Stat(filepath.Join(job.Directory, job.Filename)); !os.IsNotExist(err) {
			t.Fatal("错误内容被发布")
		}
	}
}

// TestRefreshIdentityFailurePreservesPrefix 生产刷新路径遇到版本变化或权限撤销时只解析一次，旧前缀不变。
func TestRefreshIdentityFailurePreservesPrefix(t *testing.T) {
	for _, denied := range []bool{false, true} {
		f := hftest.New(t, false)
		client := New(nil, f.Client())
		defer client.Close()
		engine := transfer.New()
		defer engine.Close()
		id, meta, err := client.Prepare(context.Background(), hftest.Link, engine)
		if err != nil {
			t.Fatal(err)
		}
		job := sourceJob(t, client, *id, meta)
		chunks := job.Progress.Snapshot()
		chunks[0].Downloaded = 4
		job.Progress = transfer.RestoreProgress(chunks)
		if err := os.MkdirAll(job.ChunkDirectory, 0700); err != nil {
			t.Fatal(err)
		}
		part := filepath.Join(job.ChunkDirectory, "0.part")
		if err := os.WriteFile(part, f.Payload[:4], 0600); err != nil {
			t.Fatal(err)
		}
		f.Expire.Store(true)
		if denied {
			f.DenyRefresh.Store(true)
		} else {
			f.Changed.Store(true)
		}
		ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
		err = engine.Run(ctx, job)
		cancel()
		if err == nil || f.API.Load() != 2 {
			t.Fatalf("刷新失败未收敛：API=%d，错误=%v", f.API.Load(), err)
		}
		actual, err := os.ReadFile(part)
		if err != nil || !bytes.Equal(actual, f.Payload[:4]) {
			t.Fatal("原有效前缀被修改")
		}
	}
}
