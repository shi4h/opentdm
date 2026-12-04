package main

import (
	"opentdm/internal/tasks"
	"sync"

	"github.com/wailsapp/wails/v3/pkg/application"
	"github.com/wailsapp/wails/v3/pkg/events"
)

type WindowService struct {
	app      *application.App
	manager  *tasks.Manager
	mu       sync.Mutex
	selected string
	revision uint64
}

type DetailSelection struct {
	ID       string `json:"id"`
	Revision uint64 `json:"revision"`
}

type CurrentDetails struct {
	DetailSelection
	Task *tasks.DetailView `json:"task"`
}

// selectTask 为选择分配单调版本；A→B→A 也有不同身份，旧请求不能覆盖重新打开的 A。
func (s *WindowService) selectTask(id string) DetailSelection {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.selected != id {
		s.selected = id
		s.revision++
	}
	return DetailSelection{ID: s.selected, Revision: s.revision}
}

// OpenTaskDetails 在 UI 线程串行更新身份与窗口；连续打开只复用一个详情实例。
func (s *WindowService) OpenTaskDetails(id string) {
	application.InvokeSync(func() {
		selection := s.selectTask(id)
		window := s.openDetailsWindow()
		window.EmitEvent("details:selected", selection)
	})
}

// SelectTaskDetails 让已打开的详情跟随主列表选择；详情关闭时不创建窗口或启动刷新。
func (s *WindowService) SelectTaskDetails(id string) {
	application.InvokeSync(func() {
		if window, exists := s.app.Window.GetByName("details"); exists {
			window.EmitEvent("details:selected", s.selectTask(id))
		}
	})
}

// CurrentDetails 将选择版本与单任务快照绑定；不存在的任务返回空态，绝不残留上一任务。
func (s *WindowService) CurrentDetails() CurrentDetails {
	s.mu.Lock()
	defer s.mu.Unlock()
	detail := s.manager.Details(s.selected)
	// 删除后提升选择版本并清空身份，迟到的旧任务快照不能覆盖已经显示的空态。
	if s.selected != "" && detail == nil {
		s.selected = ""
		s.revision++
	}
	return CurrentDetails{DetailSelection: DetailSelection{ID: s.selected, Revision: s.revision}, Task: detail}
}

// OpenDetails 打开空任务详情；在 UI 线程内串行查找与创建，连续点击也只产生一个窗口。
func (s *WindowService) OpenDetails() {
	application.InvokeSync(func() { s.openDetailsWindow() })
}

// openDetailsWindow 仅从 UI 线程调用；关闭销毁 WebView，重开才分配新的渲染资源。
func (s *WindowService) openDetailsWindow() application.Window {
	if existing, ok := s.app.Window.GetByName("details"); ok {
		existing.Show()
		existing.Focus()
		return existing
	}
	window := s.app.Window.NewWithOptions(application.WebviewWindowOptions{
		Name: "details", Title: "下载详情 — OpenTDM", URL: "/details.html",
		Width: 720, Height: 560, MinWidth: 520, MinHeight: 420,
		BackgroundColour: application.NewRGB(248, 249, 251),
		Windows:          application.WindowsWindow{Theme: application.Light},
	})
	// 原生关闭按钮也通知前端清理计时器；下载归管理器所有，不随详情窗口结束。
	window.RegisterHook(events.Common.WindowClosing, func(*application.WindowEvent) { window.EmitEvent("details:closing") })
	return window
}
