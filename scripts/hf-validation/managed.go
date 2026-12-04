package main

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"time"

	"opentdm/internal/huggingface"
	"opentdm/internal/tasks"
	"opentdm/internal/transfer"
)

// runManagedPublic 验证正式新增入口、来源固定身份和任务持久化；只使用新临时 profile 的匿名凭据。
func runManagedPublic(ctx context.Context, evidence *publicEvidence) error {
	evidence.Mode = "manager"
	info, err := getModelInfo(ctx)
	if err != nil {
		return err
	}
	for _, file := range info.Siblings {
		if file.Name == publicFile && file.LFS != nil {
			evidence.ExpectedSize, evidence.ExpectedSHA256 = file.LFS.Size, file.LFS.SHA256
		}
	}
	if evidence.ExpectedSize <= 0 || evidence.ExpectedSize > 4*1024*1024 {
		return errors.New("公开样本不符合小文件限制")
	}
	if err := os.MkdirAll(".cache/hf-validation", 0700); err != nil {
		return err
	}
	root, err := os.MkdirTemp(".cache/hf-validation", "managed-")
	if err != nil {
		return err
	}
	root, err = filepath.Abs(root)
	if err != nil {
		return err
	}
	directory := filepath.Join(root, "downloads")
	manager, err := tasks.New(filepath.Join(root, "data"), directory)
	if err != nil {
		return err
	}
	defer func() {
		stop, cancel := context.WithTimeout(context.Background(), 5*time.Second)
		defer cancel()
		if manager.Shutdown(stop) == nil {
			_ = manager.Close()
		}
	}()
	// 固定小样本提交并走 blob 页面链接，验证用户输入规范化而不执行整个仓库下载。
	result := manager.Add(tasks.AddRequest{Submission: "hf-managed-validation", URL: "https://huggingface.co/" + publicRepo + "/blob/" + info.SHA + "/" + publicFile, Directory: directory})
	if result.Error != "" {
		return errors.New(result.Error)
	}
	ticker := time.NewTicker(50 * time.Millisecond)
	defer ticker.Stop()
	for {
		view := manager.Snapshot().Tasks[0]
		if view.State == "failed" {
			return errors.New(view.Error)
		}
		if view.State == "completed" {
			break
		}
		select {
		case <-ctx.Done():
			return ctx.Err()
		case <-ticker.C:
		}
	}
	data, err := os.ReadFile(filepath.Join(root, "data", "tasks.json"))
	if err != nil {
		return err
	}
	var database struct {
		Records []tasks.Record `json:"records"`
	}
	if err := json.Unmarshal(data, &database); err != nil {
		return err
	}
	if len(database.Records) != 1 || database.Records[0].HuggingFace == nil {
		return errors.New("任务未保存 HF 来源身份")
	}
	record := database.Records[0]
	evidence.Commit, evidence.Probe, evidence.Chunks = record.HuggingFace.Commit, record.Meta, len(record.Chunks)
	if record.HuggingFace.Commit != info.SHA || manager.HFTokenStatus().Configured {
		return errors.New("版本或匿名凭据条件不符")
	}
	// 对真实固定来源再走一次恢复校验，验证无缓存元数据请求与可信身份比较均可用。
	source := huggingface.New(nil, nil)
	defer source.Close()
	engine := transfer.New()
	defer engine.Close()
	if _, err := source.Revalidate(ctx, *record.HuggingFace, engine); err != nil {
		return err
	}
	evidence.Revalidated = true
	file, err := os.Open(filepath.Join(directory, publicFile))
	if err != nil {
		return err
	}
	defer file.Close()
	digest := sha256.New()
	evidence.ActualSize, err = io.Copy(digest, file)
	if err != nil {
		return err
	}
	evidence.ActualSHA256 = hex.EncodeToString(digest.Sum(nil))
	if evidence.ActualSize != evidence.ExpectedSize || evidence.ActualSHA256 != evidence.ExpectedSHA256 {
		return fmt.Errorf("管理器下载内容校验失败")
	}
	evidence.Passed = true
	return nil
}
