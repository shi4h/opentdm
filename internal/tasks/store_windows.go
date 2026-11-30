package tasks

import (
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
}
type database struct {
	Version int      `json:"version"`
	Records []Record `json:"records"`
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
	if data.Version != 1 || len(data.Records) > 10000 {
		return nil, errors.New("任务库版本或任务数超出支持范围")
	}
	return data.Records, nil
}

// save 先同步关闭临时快照，再原子替换任务库；任何失败保留旧库并返回上层禁止静默退出。
func (s *store) save(records []Record) error {
	// 保存与加载采用同一大小上限，避免本次保存成功却导致下次启动无法读取。
	data, err := json.Marshal(database{Version: 1, Records: records})
	if err != nil {
		return err
	}
	if len(data) > 16*1024*1024 || len(records) > 10000 {
		return errors.New("任务记录达到当前版本存储上限")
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
	return windows.MoveFileEx(from, to, windows.MOVEFILE_REPLACE_EXISTING|windows.MOVEFILE_WRITE_THROUGH)
}
