package tasks

import (
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"unsafe"

	"golang.org/x/sys/windows"
)

type cleanupPlan struct {
	root, id  string
	chunks    int
	protected []string
}

// cleanupMessage 将常见占用和权限错误说明为可处理原因，保留其他经过脱敏的系统诊断。
func cleanupMessage(err error) string {
	if errors.Is(err, windows.ERROR_SHARING_VIOLATION) {
		return "文件被其他程序占用，请关闭占用程序后重试删除"
	}
	if errors.Is(err, windows.ERROR_ACCESS_DENIED) {
		return "没有清理权限或文件为只读，请检查文件权限后重试删除"
	}
	return publicError(err)
}

// cleanupPlanLocked 捕获可信内部根和最终文件保护路径；清理执行者不读取并发变化的任务列表。
func (m *Manager) cleanupPlanLocked(item *task) cleanupPlan {
	plan := cleanupPlan{root: m.store.directory, id: item.record.ID, chunks: len(item.progress.Snapshot())}
	for _, other := range m.tasks {
		plan.protected = append(plan.protected, filepath.Join(other.record.Directory, other.record.Meta.Filename))
	}
	for _, receipt := range m.store.deleted {
		if receipt.ProtectedFinal != "" {
			plan.protected = append(plan.protected, receipt.ProtectedFinal)
		}
	}
	return plan
}

// cleanTaskChunks 供已持管理锁的正常完成分支使用，自动清理与用户删除共用同一严格边界。
func (m *Manager) cleanTaskChunks(item *task) error { return cleanChunks(m.cleanupPlanLocked(item)) }

// cleanupChild 用父目录句柄定位一个字面名称，拒绝重解析点并禁止共享删除，消除检查后替换目录的窗口。
func cleanupChild(parent windows.Handle, name string, directory, deleting bool) (windows.Handle, error) {
	if name == "" || name == "." || name == ".." || strings.ContainsAny(name, `\/:`) {
		return 0, errors.New("清理路径包含非法分量")
	}
	unicode, err := windows.NewNTUnicodeString(name)
	if err != nil {
		return 0, err
	}
	attributes := windows.OBJECT_ATTRIBUTES{RootDirectory: parent, ObjectName: unicode, Attributes: windows.OBJ_CASE_INSENSITIVE}
	attributes.Length = uint32(unsafe.Sizeof(attributes))
	var status windows.IO_STATUS_BLOCK
	var handle windows.Handle
	access := uint32(windows.FILE_GENERIC_READ)
	if deleting {
		access |= windows.DELETE
	}
	// 数据根的其他任务仍需保存快照，因此祖先允许共享写入；禁止共享删除继续固定目录身份。
	share := uint32(windows.FILE_SHARE_READ)
	if directory && !deleting {
		share |= windows.FILE_SHARE_WRITE
	}
	// OPEN_REPARSE_POINT 打开链接自身供检查，绝不沿链接进入其他任务或用户目录。
	err = windows.NtCreateFile(&handle, access, &attributes, &status, nil, 0, share, windows.FILE_OPEN, windows.FILE_OPEN_REPARSE_POINT|windows.FILE_SYNCHRONOUS_IO_NONALERT, 0, 0)
	if err != nil {
		if code, ok := err.(windows.NTStatus); ok {
			err = code.Errno()
		}
		return 0, err
	}
	if err := cleanupHandleType(handle, directory); err != nil {
		windows.CloseHandle(handle)
		return 0, err
	}
	return handle, nil
}

// cleanupHandleType 在实际打开的对象上核验类型；Junction 与其他重解析点一律拒绝，不只识别符号链接。
func cleanupHandleType(handle windows.Handle, directory bool) error {
	var info windows.ByHandleFileInformation
	if err := windows.GetFileInformationByHandle(handle, &info); err != nil {
		return err
	}
	if info.FileAttributes&windows.FILE_ATTRIBUTE_REPARSE_POINT != 0 {
		return errors.New("临时块路径包含目录链接或重解析点，拒绝清理")
	}
	if (info.FileAttributes&windows.FILE_ATTRIBUTE_DIRECTORY != 0) != directory {
		return errors.New("临时块路径类型异常，拒绝清理")
	}
	return nil
}

// pinCleanupRoot 从本地卷根逐层固定数据目录，所有祖先不允许重命名或删除，避免通过上层路径交换越界。
func pinCleanupRoot(root string) ([]windows.Handle, error) {
	absolute, err := filepath.Abs(root)
	if err != nil {
		return nil, err
	}
	volume := filepath.VolumeName(absolute)
	if len(volume) != 2 || volume[1] != ':' {
		return nil, errors.New("安全清理当前只支持本地盘符目录")
	}
	path, err := windows.UTF16PtrFromString(volume + `\`)
	if err != nil {
		return nil, err
	}
	handle, err := windows.CreateFile(path, windows.FILE_GENERIC_READ, windows.FILE_SHARE_READ|windows.FILE_SHARE_WRITE, nil, windows.OPEN_EXISTING, windows.FILE_FLAG_BACKUP_SEMANTICS|windows.FILE_FLAG_OPEN_REPARSE_POINT, 0)
	if err != nil {
		return nil, err
	}
	handles := []windows.Handle{handle}
	// 相对打开只接受单层名称，句柄核验与无共享删除覆盖到整个祖先链。
	for _, part := range strings.Split(strings.TrimPrefix(absolute[len(volume):], `\`), `\`) {
		if part == "" {
			continue
		}
		next, err := cleanupChild(handles[len(handles)-1], part, true, false)
		if err != nil {
			closeCleanupHandles(handles)
			return nil, err
		}
		handles = append(handles, next)
	}
	return handles, nil
}

// closeCleanupHandles 逆序释放本轮固定句柄，子目录清理结束之后才解除祖先路径保护。
func closeCleanupHandles(handles []windows.Handle) {
	for index := len(handles) - 1; index >= 0; index-- {
		_ = windows.CloseHandle(handles[index])
	}
}

// deleteCleanupHandle 只删除已经核验和固定的对象；不重新按路径查找，也不修改只读权限来强制清理。
func deleteCleanupHandle(handle windows.Handle) error {
	flag := byte(1)
	return windows.SetFileInformationByHandle(handle, windows.FileDispositionInfo, &flag, 1)
}

// cleanChunks 仅删除任务自身的平面分块目录；未知文件、嵌套目录、链接和最终文件一律保留并报错。
func cleanChunks(plan cleanupPlan) error {
	if !safeID.MatchString(plan.id) || plan.chunks < 1 || plan.chunks > 32 {
		return errors.New("临时块所有权信息无效")
	}
	handles, err := pinCleanupRoot(plan.root)
	if err != nil {
		return err
	}
	defer closeCleanupHandles(handles)
	parent, err := cleanupChild(handles[len(handles)-1], "chunks", true, false)
	if errors.Is(err, os.ErrNotExist) {
		return nil
	}
	if err != nil {
		return err
	}
	defer windows.CloseHandle(parent)
	dir, err := cleanupChild(parent, plan.id, true, true)
	if errors.Is(err, os.ErrNotExist) {
		return nil
	}
	if err != nil {
		return err
	}
	// os.File 接管此句柄用于列举；后续删除仍使用同一个对象，避免路径被检查后替换。
	file := os.NewFile(uintptr(dir), "task-chunks")
	if file == nil {
		windows.CloseHandle(dir)
		return errors.New("无法读取临时块目录")
	}
	defer file.Close()
	directory := filepath.Join(plan.root, "chunks", plan.id)
	for _, final := range plan.protected {
		if !pathWithin(directory, final) {
			continue
		}
		if _, err := os.Lstat(final); err == nil {
			return errors.New("临时块目录中存在最终文件，拒绝清理；请先移出该文件")
		} else if !errors.Is(err, os.ErrNotExist) {
			return err
		}
	}
	entries, err := file.ReadDir(33)
	if err != nil && !errors.Is(err, io.EOF) {
		return err
	}
	// 先检查完整名单，再持有全部分块句柄；任何异常都在删除第一个文件前返回。
	var parts []windows.Handle
	defer func() { closeCleanupHandles(parts) }()
	for _, entry := range entries {
		index, err := strconv.Atoi(strings.TrimSuffix(entry.Name(), ".part"))
		if err != nil || index < 0 || index >= plan.chunks || entry.Name() != fmt.Sprintf("%d.part", index) {
			return errors.New("临时块目录包含未知文件或子目录，拒绝清理")
		}
		part, err := cleanupChild(dir, entry.Name(), false, true)
		if err != nil {
			return err
		}
		parts = append(parts, part)
	}
	for _, part := range parts {
		if err := deleteCleanupHandle(part); err != nil {
			return err
		}
	}
	closeCleanupHandles(parts)
	parts = nil
	// 标记目录删除只会删除空目录；并发出现的未知内容会使它失败，保留记录供重试。
	if err := deleteCleanupHandle(dir); err != nil {
		return err
	}
	return file.Close()
}
