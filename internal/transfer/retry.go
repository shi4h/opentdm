package transfer

import (
	"context"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"strconv"
	"strings"
	"time"

	"opentdm/internal/diagnostics"
)

const (
	MaxChunkAttempts      = 12
	MaxNoProgressFailures = 3
	MaxRetryWait          = 10 * time.Minute
)

// parseRetryAfter 把合法秒数或 HTTP 日期转成最早请求时刻；超大秒数饱和处理，不能溢出为立即重试。
func parseRetryAfter(value string, now time.Time) time.Time {
	value = strings.TrimSpace(value)
	if value == "" {
		return time.Time{}
	}
	if strings.Trim(value, "0123456789") == "" {
		seconds, err := strconv.ParseUint(value, 10, 64)
		maximum := uint64((1<<63 - 1) / int64(time.Second))
		if err != nil || seconds > maximum {
			seconds = maximum
		}
		return now.Add(time.Duration(seconds) * time.Second)
	}
	// 已过期的日期和非法值交给本地退避；原始响应头从不进入错误或日志。
	if at, err := http.ParseTime(value); err == nil && at.After(now) {
		return at
	}
	return time.Time{}
}

type retryBudget struct {
	noProgress int
	waited     time.Duration
}

// next 同时限制无进展失败、总尝试与累计计划等待；有效前缀可恢复预算，但不能越过硬上限。
func (b *retryBudget) next(err error, attempt int, progressed bool, base time.Duration) (time.Duration, string) {
	if progressed {
		b.noProgress = 0
	} else {
		b.noProgress++
	}
	if !retryable(err) {
		return 0, "不可自动恢复的错误"
	}
	if attempt >= MaxChunkAttempts {
		return 0, "已达到分块总尝试上限"
	}
	if b.noProgress >= MaxNoProgressFailures {
		return 0, "连续三次没有有效续传进展"
	}
	// 有进展后从短退避起步；没有进展才指数增长，服务端指定等待为不可截短的下限。
	delay := backoff(max(0, b.noProgress-1), base)
	var remote remoteError
	if errors.As(err, &remote) {
		delay = max(delay, time.Until(remote.retryAt))
	}
	if delay > MaxRetryWait-b.waited {
		return 0, "重试等待超出十分钟累计预算"
	}
	b.waited += delay
	return delay, ""
}

type attemptEvent struct {
	attempt int
	start   int64
	end     int64
	written int64
	elapsed time.Duration
	delay   time.Duration
	reason  string
	err     error
}

// logAttempt 在输出边界按来源脱敏；每次失败只写一条摘要，不记录正文、认证头或原始链接。
func logAttempt(job Job, index int, event attemptEvent) {
	stage, _, _ := FailureDetails(event.err)
	kind := "其他错误"
	var remote remoteError
	switch {
	case errors.Is(event.err, ErrCheckpoint):
		kind = "断点同步失败"
	case errors.As(event.err, &remote):
		kind = fmt.Sprintf("HTTP %d", remote.status)
	case errors.Is(event.err, io.ErrUnexpectedEOF):
		kind = "提前断流"
	case errors.Is(event.err, context.DeadlineExceeded):
		kind = "无数据超时"
	}
	// 单条错误也有界；即使服务端回显签名片段，已知源查询值仍会被去掉。
	reason := []rune(diagnostics.ForSource(event.err.Error(), job.URL))
	if len(reason) > 2048 {
		reason = append(reason[:2048], '…')
	}
	next := ""
	if event.delay > 0 {
		next = time.Now().Add(event.delay).UTC().Format(time.RFC3339Nano)
	}
	slog.Warn("分块传输失败", "task", job.ID, "chunk", index+1, "attempt", event.attempt,
		"attemptLimit", MaxChunkAttempts, "stage", stage, "kind", kind, "start", event.start,
		"end", event.end, "written", event.written, "elapsed", event.elapsed, "retryAfter", event.delay,
		"nextAttemptAt", next, "stopReason", event.reason, "error", string(reason))
}

// downloadChunk 对同一版本的有效进展提供十二次总机会；三次无进展或过长等待会更早停止。
func (e *Engine) downloadChunk(ctx context.Context, job Job, index int, chunk Chunk) error {
	defer job.Progress.setRetry(index, 0, time.Time{})
	budget := retryBudget{}
	for attempt := 1; attempt <= MaxChunkAttempts; attempt++ {
		before := chunk.Downloaded
		if !job.Meta.CanResume() {
			before = 0
		}
		started := time.Now()
		job.Progress.setActive(index, true)
		err := e.transferChunk(ctx, job, index, &chunk)
		job.Progress.setActive(index, false)
		if err == nil {
			chunk.Complete = true
			job.Progress.set(index, chunk)
			return nil
		}
		// 用户取消不登记一次网络故障；同步失败必须保留，不能误报安全暂停。
		if ctx.Err() != nil && !errors.Is(err, ErrCheckpoint) {
			return ctx.Err()
		}
		written := max(int64(0), chunk.Downloaded-before)
		delay, reason := budget.next(err, attempt, job.Meta.CanResume() && written > 0, e.RetryDelay)
		logAttempt(job, index, attemptEvent{attempt: attempt, start: chunk.Start + before, end: chunk.End,
			written: written, elapsed: time.Since(started), delay: delay, reason: reason, err: err})
		if reason != "" {
			stage, _, _ := FailureDetails(err)
			return &Failure{Stage: stage, Chunk: index + 1, Attempts: attempt, AttemptLimit: MaxChunkAttempts,
				Cause: fmt.Errorf("%w；%s", err, reason)}
		}
		// 仅真实等待时登记下一次尝试；定时器可由暂停、退出和上游取消立即打断。
		job.Progress.setRetry(index, attempt+1, time.Now().Add(delay))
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
