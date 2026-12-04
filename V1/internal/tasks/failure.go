package tasks

import (
	"errors"
	"fmt"
	"log/slog"
	"time"

	"opentdm/internal/diagnostics"
	"opentdm/internal/transfer"
)

// recordFailure 保存最近一次失败的阶段和时间；原始 URL 只用于脱敏，不进入错误文本。
func recordFailure(item *task, err error) {
	r := &item.record
	r.State, r.ErrorAt = "failed", time.Now().UTC()
	r.ErrorStage, r.ErrorChunk, r.ErrorAttempts = transfer.FailureDetails(err)
	r.ErrorAttemptLimit = transfer.FailureAttemptLimit(err)
	r.Error = diagnostics.ForSource(err.Error(), r.URL)
	// 单条错误有界，服务器或系统异常长文本不能使任务库无节制增长。
	if text := []rune(r.Error); len(text) > 2048 {
		r.Error = string(text[:2048]) + "…"
	}
	// 最终故障同样进入有界日志；只使用已按来源脱敏的原因，保留成功后清除快照前的线索。
	slog.Warn("下载任务失败", "task", r.ID, "stage", r.ErrorStage, "chunk", r.ErrorChunk,
		"attempts", r.ErrorAttempts, "attemptLimit", r.ErrorAttemptLimit, "error", r.Error)
}

// recoveryFailureLocked 手动重试的校验失败也落盘，保留同一任务身份；暂停继续沿用已有操作反馈。
func (m *Manager) recoveryFailureLocked(item *task, state, stage string, err error) ActionResult {
	item.notice = "恢复校验失败：" + diagnostics.ForSource(err.Error(), item.record.URL)
	if state == "failed" {
		recordFailure(item, transfer.AtStage(stage, err))
		if saveErr := m.saveLocked(); saveErr != nil {
			m.storageError = publicError(saveErr)
			m.cancel()
			return ActionResult{Error: item.notice + "；错误记录保存失败：" + m.storageError}
		}
	}
	return ActionResult{Error: item.notice}
}

// Diagnostic 只复制诊断所需字段，不包含文件名、保存目录、源链接、请求头或版本标识。
func (m *Manager) Diagnostic(id string) (string, error) {
	m.mu.Lock()
	defer m.mu.Unlock()
	item := m.findLocked(id)
	if item == nil || item.record.Error == "" {
		return "", errors.New("当前任务没有可复制的失败记录")
	}
	r := item.record
	stage := r.ErrorStage
	if stage == "" {
		stage = "未记录（早期任务）"
	}
	when := "未记录"
	if !r.ErrorAt.IsZero() {
		when = r.ErrorAt.Format(time.RFC3339)
	}
	// 即使读取的是早期错误记录，也再次按源凭据脱敏，防止历史文本进入剪贴板。
	reason := diagnostics.ForSource(r.Error, r.URL)
	limit := "未记录（历史记录或不适用）"
	if r.ErrorAttemptLimit > 0 {
		limit = fmt.Sprint(r.ErrorAttemptLimit)
	}
	return fmt.Sprintf("OpenTDM 下载诊断\n任务：%s\n阶段：%s\n时间：%s\n失败分块：%d（0 表示不适用或未记录）\n该分块尝试：%d 次（0 表示未记录）\n总尝试上限：%s\n原因：%s\n", r.ID, stage, when, r.ErrorChunk, r.ErrorAttempts, limit, reason), nil
}
