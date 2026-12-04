package tasks

import (
	"bytes"
	"crypto/sha256"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"

	"golang.org/x/sys/windows"
)

type store struct {
	directory string
	lock      windows.Handle
	version   int
	deleted   []deletedRecord
}

type deletedRecord struct {
	ID             string `json:"id"`
	Submission     string `json:"submission"`
	ProtectedFinal string `json:"protectedFinal,omitempty"`
}
type database struct {
	Version int             `json:"version"`
	Records []Record        `json:"records"`
	Deleted []deletedRecord `json:"deleted,omitempty"`
}

// openStore 通过无共享文件句柄独占整个数据目录，进程异常退出也会自动释放，不依赖删除锁文件。
func openStore(directory string) (*store, error) {
	if err := os.MkdirAll(directory, 0o700); err != nil {
		return nil, err
	}
	lockPath, err := windows.UTF16PtrFromString(filepath.Join(directory, "instance.lock"))
	if err != nil {
		return nil, err
	}
	handle, err := windows.CreateFile(lockPath, windows.GENERIC_READ|windows.GENERIC_WRITE, 0, nil, windows.OPEN_ALWAYS, windows.FILE_ATTRIBUTE_NORMAL, 0)
	if err != nil {
		return nil, fmt.Errorf("无法独占 OpenTDM 数据目录，应用可能已经运行：%w", err)
	}
	return &store{directory: directory, lock: handle}, nil
}

// close 只释放当前实例的系统锁，保留任务库和分块，不清理任何用户文件。
func (s *store) close() error { return windows.CloseHandle(s.lock) }

// load 对现有任务库严格解码；损坏时拒绝启动，不能静默重建空库覆盖用户记录。
func (s *store) load() ([]Record, error) {
	file, err := os.Open(filepath.Join(s.directory, "tasks.json"))
	if errors.Is(err, os.ErrNotExist) {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	defer file.Close()
	info, err := file.Stat()
	if err != nil {
		return nil, err
	}
	if info.Size() > 16*1024*1024 {
		return nil, errors.New("任务库超过 16 MiB 支持上限，已保留原文件")
	}
	var data database
	decoder := json.NewDecoder(io.LimitReader(file, 16*1024*1024+1))
	if err := decoder.Decode(&data); err != nil {
		return nil, fmt.Errorf("任务库读取失败：%w", err)
	}
	// 明确版本和尾部边界；未来版本或部分写入不按当前结构猜测修复。
	var extra any
	if err := decoder.Decode(&extra); err != io.EOF {
		return nil, errors.New("任务库包含无效的尾部内容")
	}
	if (data.Version != 1 && data.Version != 2) || len(data.Records) > 10000 || len(data.Deleted) > 100000 {
		return nil, errors.New("任务库版本或任务数超出支持范围")
	}
	// 版本二才解释删除标记与回执，旧程序会拒绝该版本，避免忽略待清理标记后误恢复。
	if err := validateDeleted(data); err != nil {
		return nil, err
	}
	s.version, s.deleted = data.Version, data.Deleted
	return data.Records, nil
}

// validateDeleted 拒绝伪造或互相冲突的删除身份；最小回执不保留下载链接及凭据。
func validateDeleted(data database) error {
	ids, submissions := make(map[string]bool), make(map[string]bool)
	for _, record := range data.Records {
		if data.Version == 1 && record.Removing {
			return errors.New("旧版任务库不能包含删除状态")
		}
		ids[record.ID], submissions[record.Submission] = true, true
	}
	// 删除记录只服务于重复操作和陈旧提交拒绝，不能与仍存在的任务共用身份。
	for _, receipt := range data.Deleted {
		if data.Version != 2 || !safeID.MatchString(receipt.ID) || len(receipt.Submission) < 8 || len(receipt.Submission) > 80 || ids[receipt.ID] || submissions[receipt.Submission] {
			return errors.New("任务库包含无效或冲突的删除回执")
		}
		if receipt.ProtectedFinal != "" && !filepath.IsAbs(receipt.ProtectedFinal) {
			return errors.New("删除回执中的文件保护路径无效")
		}
		ids[receipt.ID], submissions[receipt.Submission] = true, true
	}
	return nil
}

// backupV1 在第一次替换旧库前同步一份内容寻址备份；备份失败时旧库保持不动，不声称无损降级。
func (s *store) backupV1() error {
	if s.version != 1 {
		return nil
	}
	data, err := os.ReadFile(filepath.Join(s.directory, "tasks.json"))
	if err != nil {
		return err
	}
	digest := sha256.Sum256(data)
	filename := filepath.Join(s.directory, fmt.Sprintf("tasks.v1-%x.backup.json", digest[:12]))
	file, err := os.OpenFile(filename, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0600)
	// 上次替换失败可能已经留下同一备份，只有内容完全一致才复用，绝不覆盖已有备份。
	if errors.Is(err, os.ErrExist) {
		existing, readErr := os.ReadFile(filename)
		if readErr != nil {
			return readErr
		}
		if !bytes.Equal(existing, data) {
			return errors.New("旧库备份内容不一致，停止升级")
		}
		return nil
	}
	if err != nil {
		return err
	}
	complete := false
	// 写入或同步失败只移除本次独占创建的半份备份，使修复磁盘后可以再次升级。
	defer func() {
		file.Close()
		if !complete {
			_ = os.Remove(filename)
		}
	}()
	if _, err := file.Write(data); err != nil {
		return err
	}
	if err := file.Sync(); err != nil {
		return err
	}
	if err := file.Close(); err != nil {
		return err
	}
	complete = true
	return nil
}

// save 先同步关闭临时快照，再原子替换任务库；任何失败保留旧库并返回上层禁止静默退出。
func (s *store) save(records []Record) error {
	// 保存与加载采用同一大小上限，避免本次保存成功却导致下次启动无法读取。
	data, err := json.Marshal(database{Version: 2, Records: records, Deleted: s.deleted})
	if err != nil {
		return err
	}
	if len(data) > 16*1024*1024 || len(records) > 10000 || len(s.deleted) > 100000 {
		return errors.New("任务记录达到当前版本存储上限")
	}
	// 有效旧任务可直接读取，只有真正写入时升级；在任何替换动作前完成备份。
	if err := s.backupV1(); err != nil {
		return fmt.Errorf("升级前备份失败：%w", err)
	}
	file, err := os.CreateTemp(s.directory, ".tasks-*.tmp")
	if err != nil {
		return err
	}
	defer os.Remove(file.Name())
	defer file.Close()
	if _, err := file.Write(data); err != nil {
		return err
	}
	if err := file.Sync(); err != nil {
		return err
	}
	if err := file.Close(); err != nil {
		return err
	}
	// 目标只允许本应用 tasks.json；替换数据库与禁止覆盖最终下载文件是不同语义。
	from, err := windows.UTF16PtrFromString(file.Name())
	if err != nil {
		return err
	}
	to, err := windows.UTF16PtrFromString(filepath.Join(s.directory, "tasks.json"))
	if err != nil {
		return err
	}
	if err := windows.MoveFileEx(from, to, windows.MOVEFILE_REPLACE_EXISTING|windows.MOVEFILE_WRITE_THROUGH); err != nil {
		return err
	}
	s.version = 2
	return nil
}
