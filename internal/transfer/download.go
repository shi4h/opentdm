package transfer

import (
	"context"
	"errors"
	"fmt"
	"io"
	"net/http"
	"os"
	"path/filepath"
	"strconv"
	"sync"
	"time"
)

type Job struct {
	URL            string
	Directory      string
	Filename       string
	ChunkDirectory string
	Meta           Metadata
	Progress       *Progress
	Merging        func()
}

// Run 限制每任务最多八个工作线程；任一不可恢复错误会取消同任务其他传输，再等待全部落盘退出。
func (e *Engine) Run(ctx context.Context, job Job) error {
	ctx, cancel := context.WithCancel(ctx)
	defer cancel()
	if err := os.MkdirAll(job.ChunkDirectory, 0o700); err != nil {
		return AtStage("准备分块", fmt.Errorf("创建分块目录：%w", err))
	}
	chunks := job.Progress.Snapshot()
	queue := make(chan int, len(chunks))
	for index, chunk := range chunks {
		if !chunk.Complete {
			queue <- index
		}
	}
	close(queue)
	// 仅派发未完成分块；全部块已下载但上次合并失败时，仍必须再次执行合并。
	var workers sync.WaitGroup
	var first sync.Once
	var failure error
	for range min(8, len(chunks)) {
		workers.Go(func() {
			for index := range queue {
				if ctx.Err() != nil {
					return
				}
				if err := e.downloadChunk(ctx, job, index, chunks[index]); err != nil {
					first.Do(func() { failure = err; cancel() })
					return
				}
			}
		})
	}
	workers.Wait()
	if failure != nil {
		return failure
	}
	if err := ctx.Err(); err != nil {
		return err
	}
	// 合并属于独立阶段；此时下载进度可达 100%，任务仍不能显示完成。
	if job.Merging != nil {
		job.Merging()
	}
	return AtStage("合并文件", merge(ctx, job))
}

// downloadChunk 保留原版三次总尝试预算；最后一次失败直接返回，取消可打断退避等待。
func (e *Engine) downloadChunk(ctx context.Context, job Job, index int, chunk Chunk) error {
	defer job.Progress.setRetry(index, 0, time.Time{})
	for attempt := range 3 {
		// 只有取得工作槽的真实尝试才标为传输中；退避等待不占用“正在传输”的展示状态。
		job.Progress.setActive(index, true)
		err := e.transferChunk(ctx, job, index, &chunk)
		job.Progress.setActive(index, false)
		if err == nil {
			chunk.Complete = true
			job.Progress.set(index, chunk)
			return nil
		}
		if !retryable(err) || attempt == 2 {
			stage, _, _ := FailureDetails(err)
			return &Failure{Stage: stage, Chunk: index + 1, Attempts: attempt + 1, Cause: err}
		}
		// 读流错误与连接错误共用有限重试，避免断流后直接失败或无限循环。
		delay := backoff(attempt, e.RetryDelay)
		job.Progress.setRetry(index, attempt+2, time.Now().Add(delay))
		timer := time.NewTimer(delay)
		select {
		case <-ctx.Done():
			timer.Stop()
			return ctx.Err()
		case <-timer.C:
		}
	}
	return errors.New("下载未完成")
}

// transferChunk 从已落盘位置传输；非 Range 重试先截断并归零，防止重复字节和进度虚增。
func (e *Engine) transferChunk(ctx context.Context, job Job, index int, chunk *Chunk) (result error) {
	ctx, cancel := context.WithCancelCause(ctx)
	defer cancel(nil)
	// 无数据超时属于可重试网络故障；用户退出仍保留普通取消语义，不能被重试吞掉。
	defer func() {
		// 超时与同步失败同时发生时，磁盘失败优先，不能被改写为可自动重试的网络超时。
		if result != nil && !errors.Is(result, ErrCheckpoint) && errors.Is(context.Cause(ctx), context.DeadlineExceeded) {
			result = AtStage("读取数据", context.DeadlineExceeded)
		}
	}()
	if err := ctx.Err(); err != nil {
		return err
	}
	file, err := os.OpenFile(chunkPath(job.ChunkDirectory, index), os.O_CREATE|os.O_RDWR, 0o600)
	if err != nil {
		return AtStage("写入分块", fmt.Errorf("打开分块：%w", err))
	}
	// 暂停和退出也必须同步已写入的前缀；仅 Close 不能保证断点先于任务快照落盘。
	defer func() {
		if err := errors.Join(file.Sync(), file.Close()); err != nil {
			result = &Failure{Stage: "保存断点", Cause: errors.Join(result, ErrCheckpoint, err)}
		}
	}()
	if !job.Meta.Ranges {
		if err := file.Truncate(0); err != nil {
			return AtStage("写入分块", err)
		}
		chunk.Downloaded, chunk.Complete = 0, false
		job.Progress.set(index, *chunk)
	}
	if _, err := file.Seek(chunk.Downloaded, io.SeekStart); err != nil {
		return AtStage("写入分块", err)
	}
	remaining := chunk.End - chunk.Start + 1 - chunk.Downloaded
	if remaining == 0 {
		return nil
	}
	headers := map[string]string{}
	// If-Range 让源版本变化转为 200，下面的严格检查会拒绝与原块拼接。
	if job.Meta.Ranges {
		headers["Range"] = fmt.Sprintf("bytes=%d-%d", chunk.Start+chunk.Downloaded, chunk.End)
		if job.Meta.Validator != "" {
			headers["If-Range"] = job.Meta.Validator
		}
	}
	resp, err := e.request(ctx, job.URL, headers)
	if err != nil {
		return AtStage("请求下载", err)
	}
	defer resp.Body.Close()
	if err := validateResponse(resp, job.Meta, *chunk); err != nil {
		return AtStage("校验响应", err)
	}
	// 使用无数据超时而非整个文件超时，允许慢速大文件持续下载，挂起连接可有限重试。
	idle := time.AfterFunc(e.IdleTimeout, func() { cancel(context.DeadlineExceeded) })
	defer idle.Stop()
	buffer := make([]byte, 32*1024)
	for remaining > 0 {
		if err := ctx.Err(); err != nil {
			return err
		}
		n, readErr := resp.Body.Read(buffer[:min(int64(len(buffer)), remaining)])
		if n > 0 {
			written, writeErr := file.Write(buffer[:n])
			// 只计入成功写入的实际字节，短写同样是磁盘失败，不能继续声称完整。
			chunk.Downloaded += int64(written)
			remaining -= int64(written)
			job.Progress.set(index, *chunk)
			if writeErr != nil {
				return AtStage("写入分块", writeErr)
			}
			if written != n {
				return AtStage("写入分块", io.ErrShortWrite)
			}
			idle.Reset(e.IdleTimeout)
		}
		if readErr != nil && remaining > 0 {
			// 原修复：正常 EOF 也可能是短响应；必须满足预期长度才允许完成。
			if errors.Is(readErr, io.EOF) {
				return AtStage("读取数据", io.ErrUnexpectedEOF)
			}
			return AtStage("读取数据", readErr)
		}
	}
	// 成功和中断都由同一个延迟清理同步、关闭，避免每个成功块重复执行同步。
	return nil
}

// validateResponse 每次重试都核对实际响应，拒绝忽略 Range、区间偏移和资源总长变化。
func validateResponse(resp *http.Response, meta Metadata, chunk Chunk) error {
	expected := chunk.End - chunk.Start + 1 - chunk.Downloaded
	if meta.Ranges {
		start, end, total, err := contentRange(resp.Header.Get("Content-Range"))
		if resp.StatusCode != http.StatusPartialContent || err != nil || start != chunk.Start+chunk.Downloaded || end != chunk.End || total != meta.Size {
			return errors.New("服务器未返回请求的 Range 区间或源文件已变化，已停止以避免文件损坏")
		}
	} else if resp.StatusCode != http.StatusOK {
		return fmt.Errorf("完整下载需要 HTTP 200，实际为 %d", resp.StatusCode)
	}
	// 未声明长度仍允许流式读取，但实际 EOF 必须由下载循环校验。
	if resp.ContentLength >= 0 && resp.ContentLength != expected {
		return errors.New("响应长度与预计分块大小不一致")
	}
	return nil
}

// chunkPath 仅由本应用生成的目录与序号定位；不接受服务端或持久化数据提供任意分块路径。
func chunkPath(directory string, index int) string {
	return filepath.Join(directory, strconv.Itoa(index)+".part")
}
