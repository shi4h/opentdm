package transfer

import "golang.org/x/sys/windows"

// publish 在同一卷内移动且不使用 REPLACE_EXISTING，提交瞬间出现同名目标也会安全失败。
func publish(source, target string) error {
	from, err := windows.UTF16PtrFromString(source)
	if err != nil {
		return err
	}
	to, err := windows.UTF16PtrFromString(target)
	if err != nil {
		return err
	}
	return windows.MoveFileEx(from, to, windows.MOVEFILE_WRITE_THROUGH)
}
