package main

import (
	"unsafe"

	"golang.org/x/sys/windows"
)

// showStartupError 在 Wails 尚未启动时显示原生错误，重复实例不能只在不可见控制台里失败。
func showStartupError(err error) {
	message, _ := windows.UTF16PtrFromString(err.Error())
	title, _ := windows.UTF16PtrFromString("OpenTDM 无法启动")
	// 这是启动错误提示，不创建第二套 WebView 或写入已被其他实例锁定的数据目录。
	_, _, _ = windows.NewLazySystemDLL("user32.dll").NewProc("MessageBoxW").Call(0, uintptr(unsafe.Pointer(message)), uintptr(unsafe.Pointer(title)), 0x10)
}
