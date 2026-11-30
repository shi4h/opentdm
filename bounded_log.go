package main

import (
	"os"
	"sync"

	"opentdm/internal/diagnostics"
)

// boundedLog 沿用每次启动覆盖日志的既有策略，同时限制单次运行日志最多 1 MiB。
type boundedLog struct {
	mu    sync.Mutex
	file  *os.File
	size  int
	limit int
}

// Write 在完整日志记录边界清空已满日志，先脱敏再写入，不保存下载链接或凭据头。
func (w *boundedLog) Write(data []byte) (int, error) {
	w.mu.Lock()
	defer w.mu.Unlock()
	clean := []byte(diagnostics.Redact(string(data)))
	if len(clean) > w.limit {
		clean = []byte("日志记录过长，已省略。\n")
	}
	// 只重置当前已打开的 desktop.log；不生成无限数量的归档，也不清理其他项目文件。
	if w.size+len(clean) > w.limit {
		if err := w.file.Truncate(0); err != nil {
			return 0, err
		}
		if _, err := w.file.Seek(0, 0); err != nil {
			return 0, err
		}
		w.size = 0
	}
	n, err := w.file.Write(clean)
	w.size += n
	if err != nil {
		return 0, err
	}
	return len(data), nil
}
