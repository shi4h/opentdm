package main

import (
	"context"
	"embed"
	"fmt"
	"io/fs"
	"log/slog"
	"os"
	"path/filepath"
	"regexp"
	"time"

	"opentdm/internal/tasks"

	"github.com/wailsapp/wails/v3/pkg/application"
	"github.com/wailsapp/wails/v3/pkg/events"
)

//go:embed frontend/*
var frontend embed.FS

// main 启动无终端的桌面应用；启动失败同时呈现原生提示，便于双击启动时排查。
func main() {
	if err := run(); err != nil {
		slog.Error("桌面应用启动失败", "error", err)
		showStartupError(err)
		os.Exit(1)
	}
}

// run 将缓存和独立任务库定位到项目根，再加载嵌入资源；仅初始化 HTTP 下载引擎。
func run() error {
	options := parseLaunchOptions()
	root, err := projectRoot()
	if err != nil {
		return err
	}
	// 可执行文件在 build/bin 内，应用数据统一归属项目，避免触碰旧 TDM 数据。
	dataPath := filepath.Join(root, "data")
	if options.testProfile != "" {
		if !regexp.MustCompile(`^[A-Za-z0-9_-]+$`).MatchString(options.testProfile) {
			return fmt.Errorf("测试配置名称必须是单个目录名")
		}
		dataPath = filepath.Join(root, "artifacts", options.testProfile, "app-data")
	}
	manager, err := tasks.New(dataPath, filepath.Join(dataPath, "downloads"))
	if err != nil {
		return err
	}
	// 系统事件导致 Run 提前返回时仍尝试正常保存；整个应用生命期保持独占数据锁。
	defer func() {
		ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
		defer cancel()
		if err := manager.Shutdown(ctx); err == nil {
			_ = manager.Close()
		}
	}()
	if err := os.MkdirAll(dataPath, 0o700); err != nil {
		return fmt.Errorf("创建应用目录：%w", err)
	}
	logFile, err := os.OpenFile(filepath.Join(dataPath, "desktop.log"), os.O_CREATE|os.O_WRONLY|os.O_TRUNC, 0o600)
	if err != nil {
		return fmt.Errorf("创建启动日志：%w", err)
	}
	// 保持每次启动覆盖的既有日志策略；单次长时间运行也受容量限制，并统一脱敏。
	defer logFile.Close()
	logger := slog.New(slog.NewTextHandler(&boundedLog{file: logFile, limit: 1024 * 1024}, &slog.HandlerOptions{Level: slog.LevelWarn}))
	slog.SetDefault(logger)
	assets, err := fs.Sub(frontend, "frontend")
	if err != nil {
		return err
	}
	// 同一应用对象管理两个真实原生窗口，WebView2 使用专属数据目录。
	service := &WindowService{manager: manager}
	downloads := &DownloadService{manager: manager}
	app := application.New(application.Options{
		Name: "OpenTDM", Description: "HTTP 下载管理器", Logger: logger,
		Assets:   application.AssetOptions{Handler: application.BundledAssetFileServer(assets)},
		Windows:  browserOptions(dataPath, options),
		Services: []application.Service{application.NewService(service), application.NewService(downloads)},
	})
	service.app = app
	downloads.app = app
	mainWindow := app.Window.NewWithOptions(application.WebviewWindowOptions{
		Name: "main", Title: "OpenTDM", URL: "/", Width: 1040, Height: 660,
		MinWidth: 720, MinHeight: 460, BackgroundColour: application.NewRGB(248, 249, 251),
		Windows: application.WindowsWindow{Theme: application.Light},
	})
	downloads.window = mainWindow
	// 主列表的长时轮询曾导致渲染器持续增长；改成限频推送，明确只投递到主窗口。
	downloads.feed = &snapshotFeed{source: manager, publish: func(view listSnapshot) {
		mainWindow.DispatchWailsEvent(&application.CustomEvent{Name: "downloads:snapshot", Data: view})
	}}
	feedContext, stopFeed := context.WithCancel(context.Background())
	feedDone := make(chan struct{})
	go func() {
		ticker := time.NewTicker(500 * time.Millisecond)
		defer ticker.Stop()
		defer close(feedDone)
		downloads.feed.run(feedContext, ticker.C)
	}()
	// Run 返回后先停止发布再执行管理器兜底保存，关闭窗口不能遗留状态推送协程。
	defer func() { stopFeed(); <-feedDone }()
	// 接入真实下载后，主窗口必须等待工作线程停止并保存成功，不能直接退出进程。
	mainWindow.RegisterHook(events.Common.WindowClosing, func(event *application.WindowEvent) {
		event.Cancel()
		downloads.requestClose()
	})
	configureProbe(app, service, root, options)
	return app.Run()
}

// projectRoot 接受完整发布包根或源码 build/bin 布局，以文档标记定位数据根，防止单独移动 EXE 后向错误位置写数据。
func projectRoot() (string, error) {
	executable, err := os.Executable()
	if err != nil {
		return "", err
	}
	// 按可执行文件定位，不依赖快捷方式或 PowerShell 的当前目录。
	base := filepath.Dir(executable)
	for _, candidate := range []string{base, filepath.Join(base, "..", "..")} {
		root := filepath.Clean(candidate)
		if _, err := os.Stat(filepath.Join(root, "docs", "specs", "desktop-v0.md")); err == nil {
			return root, nil
		}
	}
	return "", fmt.Errorf("请完整解压 OpenTDM 发布包，或在项目的 build/bin 目录内运行")
}
