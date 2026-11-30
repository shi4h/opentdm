package main

import (
	"os"
	"path/filepath"
	"strings"
	"syscall"
	"unsafe"

	"golang.org/x/sys/windows"
)

// main 为不支持启动参数的 Orca 入口启动独立验收 profile；窗口沿应用自身策略显示，不修改发布程序。
func main() {
	executable, err := os.Executable()
	if err != nil {
		panic(err)
	}
	base := filepath.Dir(executable)
	data, err := os.ReadFile(filepath.Join(base, "launch-profile.txt"))
	if err != nil {
		panic(err)
	}
	profile := strings.TrimSpace(string(data))
	// 只允许本轮验收配置，防止误操作真实任务库或把任意参数注入启动命令。
	if profile != "ticket-07-feed-live" && profile != "ticket-07-feed-empty" {
		panic("验收 profile 不在允许范围内")
	}
	root := filepath.Clean(filepath.Join(base, "..", "..", ".."))
	arguments := " -test-profile " + profile
	// 空详情增量使用现有验收参数，仍启动同一发布 EXE，不向主程序注入诊断逻辑。
	if profile == "ticket-07-feed-empty" {
		arguments += " -details"
	}
	command, err := windows.UTF16PtrFromString(syscall.EscapeArg(filepath.Join(root, "build", "bin", "OpenTDM.exe")) + arguments)
	if err != nil {
		panic(err)
	}
	directory, err := windows.UTF16PtrFromString(root)
	if err != nil {
		panic(err)
	}
	// SW_HIDE 会把应用首个原生窗口也隐藏；采用显示但不激活，避免启动验收时抢键盘焦点。
	startup := windows.StartupInfo{Cb: uint32(unsafe.Sizeof(windows.StartupInfo{})), Flags: windows.STARTF_USESHOWWINDOW, ShowWindow: windows.SW_SHOWNOACTIVATE}
	var process windows.ProcessInformation
	if err := windows.CreateProcess(nil, command, nil, nil, false, 0, nil, directory, &startup, &process); err != nil {
		panic(err)
	}
	// 只释放启动器持有的句柄，应用独立运行，后续通过正常退出入口关闭。
	windows.CloseHandle(process.Thread)
	windows.CloseHandle(process.Process)
}
