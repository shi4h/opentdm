package main

import (
	"errors"
	"fmt"
	"runtime"
	"syscall"
	"unsafe"

	"golang.org/x/sys/windows"
)

var shellLibrary = windows.NewLazySystemDLL("shell32.dll")
var parseShellItem = shellLibrary.NewProc("SHParseDisplayName")
var openShellItem = shellLibrary.NewProc("SHOpenFolderAndSelectItems")

// revealFile 在绑定工作线程中按字面路径选中文件，不执行文件，也不经过命令行或环境变量展开。
func revealFile(path string) error {
	name, err := windows.UTF16PtrFromString(path)
	if err != nil {
		return errors.New("完成文件路径无效")
	}
	// Shell 要求 COM 已初始化且线程固定；S_FALSE 表示该线程已初始化，同样必须配对释放。
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	err = windows.CoInitializeEx(0, windows.COINIT_APARTMENTTHREADED)
	if err != nil && !errors.Is(err, syscall.Errno(1)) {
		return fmt.Errorf("无法初始化资源管理器接口：%w", err)
	}
	defer windows.CoUninitialize()
	var item unsafe.Pointer
	// 使用系统对象标识避免空格、中文、逗号和 $ 名称被重新解释；PIDL 只在本次调用内存活。
	result, _, _ := parseShellItem.Call(uintptr(unsafe.Pointer(name)), 0, uintptr(unsafe.Pointer(&item)), 0, 0)
	runtime.KeepAlive(name)
	if int32(result) < 0 || item == nil {
		return fmt.Errorf("无法解析完成文件位置（HRESULT 0x%08X）", uint32(result))
	}
	defer windows.CoTaskMemFree(item)
	// 零选择数组让系统打开此文件的父目录并选中它；读取 HRESULT，不把启动失败当成功。
	result, _, _ = openShellItem.Call(uintptr(item), 0, 0, 0)
	if int32(result) < 0 {
		return fmt.Errorf("无法打开资源管理器（HRESULT 0x%08X）", uint32(result))
	}
	return nil
}
