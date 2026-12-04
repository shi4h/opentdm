package transfer

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
)

// merge 先在目标目录写独占临时文件，校验所有块并同步关闭后原子发布；绝不覆盖已有目标。
func merge(ctx context.Context, job Job) error {
	output, err := os.CreateTemp(job.Directory, ".opentdm-*.partial")
	if err != nil {
		return fmt.Errorf("创建合并文件：%w", err)
	}
	temporary := output.Name()
	// 仅清理由本次 CreateTemp 创建的文件；失败保留分块以供后续恢复。
	defer os.Remove(temporary)
	defer output.Close()
	var offset int64
	var outputWriter io.Writer = output
	digest := sha256.New()
	if job.ExpectedSHA256 != "" {
		outputWriter = io.MultiWriter(output, digest)
	}
	buffer := make([]byte, 128*1024)
	for index, chunk := range job.Progress.Snapshot() {
		size := chunk.End - chunk.Start + 1
		if !chunk.Complete || chunk.Downloaded != size || chunk.Start != offset {
			return errors.New("分块尚未完整，不能合并")
		}
		if err := appendChunk(ctx, outputWriter, chunkPath(job.ChunkDirectory, index), size, buffer); err != nil {
			return err
		}
		offset += size
	}
	if offset != job.Meta.Size {
		return errors.New("合并后大小与下载源不一致")
	}
	// 仅当来源提供可信文件 SHA-256 时校验；摘要不符保留分块且绝不发布损坏结果。
	if job.ExpectedSHA256 != "" && hex.EncodeToString(digest.Sum(nil)) != job.ExpectedSHA256 {
		return AtStage("校验完整性", errors.New("文件 SHA-256 与来源不一致，已保留分块且未发布文件"))
	}
	// 完成标记必须晚于同步和关闭；冲突检查位于发布系统调用中，避免检查后被抢占。
	if err := ctx.Err(); err != nil {
		return err
	}
	if err := output.Sync(); err != nil {
		return fmt.Errorf("同步最终文件：%w", err)
	}
	if err := output.Close(); err != nil {
		return fmt.Errorf("关闭最终文件：%w", err)
	}
	if err := publish(temporary, filepath.Join(job.Directory, job.Filename)); err != nil {
		return AtStage("发布文件", fmt.Errorf("发布最终文件失败（请检查同名文件或目录权限）：%w", err))
	}
	return nil
}

// appendChunk 验证真实文件长度，并分批检查取消，保证退出不会等待一个无限大的合并操作。
func appendChunk(ctx context.Context, output io.Writer, filename string, expected int64, buffer []byte) error {
	input, err := os.Open(filename)
	if err != nil {
		return fmt.Errorf("读取分块：%w", err)
	}
	defer input.Close()
	info, err := input.Stat()
	if err != nil {
		return err
	}
	if info.Size() != expected {
		return errors.New("分块文件长度不匹配，不能生成完整文件")
	}
	// 每次复制不超过缓冲区，既控制内存，也让取消及时生效。
	for remaining := expected; remaining > 0; {
		if err := ctx.Err(); err != nil {
			return err
		}
		n, err := io.ReadFull(input, buffer[:min(int64(len(buffer)), remaining)])
		if err != nil {
			return err
		}
		written, err := output.Write(buffer[:n])
		if err != nil {
			return err
		}
		if written != n {
			return io.ErrShortWrite
		}
		remaining -= int64(n)
	}
	return nil
}
