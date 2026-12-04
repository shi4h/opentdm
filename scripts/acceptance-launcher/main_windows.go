// 仅为原始候选传入独立测试 profile；不注入页面脚本，不改变浏览器参数，不运行下载逻辑。
package main

import (
	"encoding/json"
	"os"
	"path/filepath"
	"regexp"
	"unsafe"

	"golang.org/x/sys/windows"
)

// main 使用不激活首窗口的原生启动参数，验证 profile 名称后保存实际进程 ID，供独立采样器使用。
func main() {
	executable, err := os.Executable()
	if err != nil {
		panic(err)
	}
	root := filepath.Dir(filepath.Dir(executable))
	evidence := filepath.Join(root, "artifacts", "download-v1", "08-acceptance")
	data, err := os.ReadFile(filepath.Join(evidence, "launcher.json"))
	if err != nil {
		panic(err)
	}
	var config struct {
		Profile     string `json:"profile"`
		QA          bool   `json:"qa"`
		MemoryProbe bool   `json:"memoryProbe"`
		MemoryFix   bool   `json:"memoryFix"`
	}
	if err := json.Unmarshal(data, &config); err != nil {
		panic(err)
	}
	if !regexp.MustCompile(`^(v1-08|memory-fixed)-[A-Za-z0-9_-]+$`).MatchString(config.Profile) {
		panic("非法测试 profile")
	}
	program := filepath.Join(root, "build", "bin", "OpenTDM-v1-08.exe")
	if config.QA {
		program = filepath.Join(root, "build", "bin", "OpenTDM-v1-08-qa.exe")
	}
	// 自检候选也限定为本项目固定文件名；不执行被系统安全软件拦截的外部 UI 控制脚本。
	if config.MemoryProbe {
		program = filepath.Join(root, "build", "bin", "OpenTDM-memory-probe.exe")
	}
	// 修复版验收与失败基线分开命名，防止覆盖旧 EXE 或把两个版本的资源证据混在一起。
	if config.MemoryFix {
		name := "OpenTDM-memory-fixed.exe"
		if config.QA {
			name = "OpenTDM-memory-fixed-qa.exe"
		}
		program = filepath.Join(root, "build", "bin", name)
	}
	application, _ := windows.UTF16PtrFromString(program)
	command, _ := windows.UTF16PtrFromString(`"` + program + `" -test-profile ` + config.Profile)
	startup := windows.StartupInfo{Flags: windows.STARTF_USESHOWWINDOW, ShowWindow: windows.SW_SHOWNOACTIVATE}
	startup.Cb = uint32(unsafe.Sizeof(startup))
	var process windows.ProcessInformation
	if err := windows.CreateProcess(application, command, nil, nil, false, 0, nil, nil, &startup, &process); err != nil {
		panic(err)
	}
	defer windows.CloseHandle(process.Process)
	defer windows.CloseHandle(process.Thread)
	record, _ := json.Marshal(map[string]any{"pid": process.ProcessId, "profile": config.Profile, "executable": program, "injected": config.QA || config.MemoryProbe})
	if err := os.WriteFile(filepath.Join(evidence, "launcher-result.json"), record, 0600); err != nil {
		panic(err)
	}
}
