package transfer

import (
	"errors"
	"fmt"
	"time"
)

// Failure 保留机器可读的失败阶段及失败分块尝试次数，Unwrap 保持原有取消与重试分类有效。
type Failure struct {
	Stage        string
	Chunk        int
	Attempts     int
	AttemptLimit int
	Cause        error
}

// Error 保留具体原因；任务层负责脱敏后才能持久化或显示，不将原始错误直接送给界面。
func (f *Failure) Error() string {
	if f.Chunk > 0 {
		return fmt.Sprintf("分块 %d：%s", f.Chunk, f.Cause)
	}
	return f.Cause.Error()
}

// Unwrap 允许 errors.Is/As 穿透阶段信息，暂停取消与磁盘错误不会因包装失去原语义。
func (f *Failure) Unwrap() error { return f.Cause }

// AtStage 给错误补上责任阶段；已有更具体阶段时保留，不把写入失败笼统改成下载失败。
func AtStage(stage string, err error) error {
	if err == nil {
		return nil
	}
	var failure *Failure
	if errors.As(err, &failure) {
		return err
	}
	return &Failure{Stage: stage, Cause: err}
}

// FailureDetails 将原始原因转换成阶段元数据，供管理器保存；未知旧错误不伪造分块或尝试次数。
func FailureDetails(err error) (string, int, int) {
	var failure *Failure
	if errors.As(err, &failure) {
		return failure.Stage, failure.Chunk, failure.Attempts
	}
	return "下载", 0, 0
}

// FailureAttemptLimit 仅返回错误发生时记录的预算；没有该字段的历史错误不能套用当前策略。
func FailureAttemptLimit(err error) int {
	var failure *Failure
	if errors.As(err, &failure) {
		return failure.AttemptLimit
	}
	return 0
}

type RetryStatus struct {
	Waiting int       `json:"waiting"`
	Attempt int       `json:"attempt"`
	Limit   int       `json:"limit"`
	At      time.Time `json:"at"`
}

// setRetry 只在真实退避等待期间登记，完成、取消或进入下一次请求时立即清除。
func (p *Progress) setRetry(index, attempt int, at time.Time) {
	p.mu.Lock()
	defer p.mu.Unlock()
	if attempt == 0 {
		delete(p.retries, index)
		return
	}
	if p.retries == nil {
		p.retries = make(map[int]RetryStatus)
	}
	p.retries[index] = RetryStatus{Attempt: attempt, Limit: MaxChunkAttempts, At: at}
}

// RetrySnapshot 汇总等待分块数和最近一次重试时刻；计数属于分块，不冒充整个任务只请求三次。
func (p *Progress) RetrySnapshot() RetryStatus {
	p.mu.Lock()
	defer p.mu.Unlock()
	result := RetryStatus{Waiting: len(p.retries)}
	for _, retry := range p.retries {
		if result.At.IsZero() || retry.At.Before(result.At) {
			result.At, result.Attempt, result.Limit = retry.At, retry.Attempt, retry.Limit
		}
	}
	return result
}
