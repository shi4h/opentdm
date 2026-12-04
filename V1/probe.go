package main

import (
	"encoding/json"
	"flag"
	"fmt"
	"os"
	"path/filepath"
	"time"

	"github.com/wailsapp/wails/v3/pkg/application"
	"github.com/wailsapp/wails/v3/pkg/events"
)

type launchOptions struct {
	softwareRendering        bool
	details                  bool
	verifyWindows            bool
	testProfile              string
	sharedSoftwareRenderer   bool
	browserSubresourceFilter bool
}

// parseLaunchOptions 提供资源验证开关；紧凑工具界面默认使用软件渲染，避免 GPU 的高基础提交。
func parseLaunchOptions() launchOptions {
	var options launchOptions
	flag.BoolVar(&options.softwareRendering, "software-rendering", true, "使用软件渲染；设为 false 可对照 GPU 硬件加速")
	flag.BoolVar(&options.details, "details", false, "资源对照：启动时打开详情")
	flag.BoolVar(&options.verifyWindows, "verify-windows", false, "执行原生窗口生命周期自检并退出")
	flag.StringVar(&options.testProfile, "test-profile", "", "验收专用：将应用数据隔离到 artifacts 下的指定目录")
	flag.BoolVar(&options.sharedSoftwareRenderer, "shared-software-renderer", true, "默认共享软件渲染辅助工作；设为 false 可对照独立辅助进程")
	flag.BoolVar(&options.browserSubresourceFilter, "browser-subresource-filter", false, "诊断对照：启用本地界面不需要的浏览器网页子资源过滤")
	flag.Parse()
	return options
}

// browserOptions 固定实际运行与验收使用同一渲染策略；保留硬件加速开关用于后续吞吐与 CPU 对照。
func browserOptions(dataPath string, options launchOptions) application.WindowsOptions {
	config := application.WindowsOptions{WebviewUserDataPath: filepath.Join(dataPath, "webview2")}
	// WebView 只展示嵌入的本地界面；规则更新后的索引曾在空闲时额外提交约 16 MiB。
	// 关闭未使用的网页子资源过滤，保留其他组件更新；外部网页不能沿用本地界面的此配置。
	if !options.browserSubresourceFilter {
		config.DisabledFeatures = []string{"SubresourceFilter"}
	}
	if options.softwareRendering {
		config.AdditionalBrowserArgs = []string{"--disable-gpu"}
		// 本地工具界面使用软件绘制，共享辅助工作减少固定提交；故障隔离取舍与验证见内存决策文档。
		if options.sharedSoftwareRenderer {
			config.AdditionalBrowserArgs = append(config.AdditionalBrowserArgs, "--in-process-gpu")
		}
	}
	return config
}

// configureProbe 在原生事件循环就绪后运行验收，普通启动不注册后台循环或轮询。
func configureProbe(app *application.App, service *WindowService, root string, options launchOptions) {
	if !options.details && !options.verifyWindows {
		return
	}
	// 直接调用本应用的窗口服务做集成检查；不替代真实键盘、鼠标和视觉验收。
	app.Event.OnApplicationEvent(events.Common.ApplicationStarted, func(*application.ApplicationEvent) {
		if options.details && !options.verifyWindows {
			service.OpenDetails()
			return
		}
		// 测试配置拥有独立证据目录，后续任务验证不能覆盖已经通过的任务 01 记录。
		evidenceGroup := "ticket-01"
		if options.testProfile != "" {
			evidenceGroup = options.testProfile
		}
		go verifyWindowLifecycle(app, service, filepath.Join(root, "artifacts", evidenceGroup))
	})
}

// verifyWindowLifecycle 验证真实窗口重复打开、关闭重开及主窗口退出路径，保存机器可读证据。
func verifyWindowLifecycle(app *application.App, service *WindowService, evidenceDirectory string) {
	report := map[string]any{"startedUtc": time.Now().UTC(), "cycles": 0, "passed": false}
	// 即使检查失败也落盘，最后经主窗口关闭钩子退出，不用杀进程伪装安全退出。
	defer func() {
		path := filepath.Join(evidenceDirectory, "window-lifecycle.json")
		if err := os.MkdirAll(filepath.Dir(path), 0o700); err != nil {
			app.Logger.Error("创建自检目录失败", "error", err)
		} else if data, err := json.MarshalIndent(report, "", "  "); err == nil {
			if err := os.WriteFile(path, data, 0o600); err != nil {
				app.Logger.Error("保存窗口自检失败", "error", err)
			}
		}
		// 关闭主窗口应结束仍打开的详情及所有 WebView2，外部采样复查进程是否残留。
		if mainWindow, exists := app.Window.GetByName("main"); exists {
			mainWindow.Close()
		} else {
			app.Quit()
		}
	}()
	for cycle := 1; cycle <= 3; cycle++ {
		if err := verifyOneWindowCycle(app, service); err != nil {
			report["error"] = err.Error()
			return
		}
		report["cycles"] = cycle
	}
	// 最后保持详情打开，再关闭主窗口，覆盖双窗口共同退出的路径。
	service.OpenDetails()
	report["passed"] = true
	report["finishedUtc"] = time.Now().UTC()
}

// verifyOneWindowCycle 检查同一详情身份被复用，销毁后主窗口仍存活且窗口数量回到一。
func verifyOneWindowCycle(app *application.App, service *WindowService) error {
	service.OpenDetails()
	first, exists := app.Window.GetByName("details")
	if !exists {
		return fmt.Errorf("详情创建失败")
	}
	// 等待原生页面完成初始化，避免只验证窗口注册表而未实际运行 WebView。
	time.Sleep(3 * time.Second)
	if !first.IsVisible() {
		return fmt.Errorf("详情已注册但原生窗口不可见")
	}
	service.OpenDetails()
	second, exists := app.Window.GetByName("details")
	if !exists || first.ID() != second.ID() || len(app.Window.GetAll()) != 2 {
		return fmt.Errorf("重复打开未复用唯一详情")
	}
	first.Close()
	deadline := time.Now().Add(10 * time.Second)
	for time.Now().Before(deadline) {
		// Wails 关闭是异步事件，需要等待原生销毁后再启动下一轮。
		if _, exists := app.Window.GetByName("details"); !exists {
			if _, mainExists := app.Window.GetByName("main"); mainExists && len(app.Window.GetAll()) == 1 {
				return nil
			}
			return fmt.Errorf("关闭详情影响了主窗口")
		}
		time.Sleep(50 * time.Millisecond)
	}
	return fmt.Errorf("详情关闭超时")
}
