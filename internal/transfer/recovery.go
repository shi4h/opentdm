package transfer

import (
	"errors"
	"fmt"
	"os"
)

// ErrCheckpoint 表示断点未能同步到磁盘，取消传输时也必须向上报告，不能误报安全暂停。
var ErrCheckpoint = errors.New("断点同步失败")

// ValidateRecovery 拒绝不可信的历史跨请求布局；只检查，不重新切块或清理旧数据。
func ValidateRecovery(meta Metadata, chunks []Chunk) error {
	if meta.CanResume() {
		return nil
	}
	// 无 Range 的历史单块始终以完整响应重下；无版本 Range 的旧块可能已混入多个版本。
	if len(chunks) != 1 || chunks[0].Start != 0 || chunks[0].End != meta.Size-1 {
		return errors.New("无可信版本标识的历史分块不能安全拼接，已保留原文件；请另建任务完整下载")
	}
	if meta.Ranges && !meta.FullResponse && chunks[0].Downloaded > 0 {
		return errors.New("历史断点缺少完整响应来源记录，不能确认同一版本，已保留原文件；请另建任务完整下载")
	}
	return nil
}

// Reconcile 只读取本任务分块的实际长度；异常中断后以磁盘事实修正进度，不发起网络或删除文件。
func Reconcile(directory string, saved []Chunk) (*Progress, bool, error) {
	chunks := append([]Chunk(nil), saved...)
	changed := false
	for index := range chunks {
		chunk := &chunks[index]
		info, err := os.Lstat(chunkPath(directory, index))
		actual := int64(0)
		// 缺失块从零补下载；超长块和非普通文件不能猜测修复，以免继续拼出错误内容。
		if err == nil {
			if !info.Mode().IsRegular() || info.Size() > chunk.End-chunk.Start+1 {
				return nil, false, fmt.Errorf("分块 %d 类型或长度异常，已保留文件，请检查后再继续", index+1)
			}
			actual = info.Size()
		} else if !errors.Is(err, os.ErrNotExist) {
			return nil, false, fmt.Errorf("核对分块 %d：%w", index+1, err)
		}
		complete := actual == chunk.End-chunk.Start+1
		changed = changed || chunk.Downloaded != actual || chunk.Complete != complete
		chunk.Downloaded, chunk.Complete = actual, complete
	}
	return RestoreProgress(chunks), changed, nil
}

// Restart 清空当前任务的内部块以完整重下；无 Range 或无版本标识时，不能拼接两次会话的内容。
func Restart(directory string, progress *Progress) error {
	for index, chunk := range progress.Snapshot() {
		if chunk.Downloaded == 0 {
			continue
		}
		file, err := os.OpenFile(chunkPath(directory, index), os.O_WRONLY, 0)
		if err != nil {
			return err
		}
		// 每块先完成截断和同步，再公开零进度；中途失败保留可重新核对的磁盘事实。
		err = file.Truncate(0)
		if err == nil {
			err = file.Sync()
		}
		err = errors.Join(err, file.Close())
		if err != nil {
			return fmt.Errorf("准备从头下载：%w", err)
		}
		chunk.Downloaded, chunk.Complete = 0, false
		progress.set(index, chunk)
	}
	return nil
}
