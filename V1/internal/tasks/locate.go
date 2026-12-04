package tasks

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
)

// CompletedFile 只按任务身份取得已发布文件，磁盘检查放在锁外，避免慢目录阻塞其他任务调度。
func (m *Manager) CompletedFile(id string) (string, error) {
	m.mu.Lock()
	item := m.findLocked(id)
	if item == nil || item.record.State != "completed" {
		m.mu.Unlock()
		return "", errors.New("请选择已完成的任务")
	}
	path := filepath.Join(item.record.Directory, item.record.Meta.Filename)
	m.mu.Unlock()
	// 完成记录是历史事实；文件被外部移动后不能退回打开父目录，制造成功定位的假象。
	info, err := os.Stat(path)
	if errors.Is(err, os.ErrNotExist) {
		return "", errors.New("完成文件已被移动或删除，无法在原保存位置定位；任务记录仍保留")
	}
	if err != nil {
		return "", fmt.Errorf("无法访问完成文件：%s", publicError(err))
	}
	if !info.Mode().IsRegular() {
		return "", errors.New("原保存位置已不是普通文件，无法定位完成文件")
	}
	return path, nil
}
