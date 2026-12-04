package main

import (
	"context"
	"sync/atomic"
	"time"

	"opentdm/internal/tasks"

	"github.com/wailsapp/wails/v3/pkg/application"
)

type DownloadService struct {
	manager  *tasks.Manager
	app      *application.App
	window   *application.WebviewWindow
	closing  atomic.Bool
	locating atomic.Bool
	feed     *snapshotFeed
}

// Add 将表单交给唯一管理器；网络校验在绑定工作线程中等待，不阻塞原生窗口事件循环。
func (s *DownloadService) Add(request tasks.AddRequest) tasks.AddResult {
	return s.manager.Add(request)
}

// AddBatch 返回逐项接收结果；已有成功任务独立存在，最后通知空闲列表读取最新事实。
func (s *DownloadService) AddBatch(request tasks.BatchAddRequest) tasks.BatchAddResult {
	defer s.window.EmitEvent("downloads:changed")
	return s.manager.AddBatch(request)
}

// ControlBatch 固定调用中的任务身份并返回逐项结果，通知主列表读取实际终态而不另建轮询。
func (s *DownloadService) ControlBatch(request tasks.BatchControlRequest) tasks.BatchControlResult {
	defer s.window.EmitEvent("downloads:changed")
	return s.manager.ControlBatch(request)
}

// HFTokenStatus 只向凭据窗口返回配置状态，不向前端回传已经保存的 Token。
func (s *DownloadService) HFTokenStatus() tasks.CredentialStatus { return s.manager.HFTokenStatus() }

// SaveHFToken 将显式输入交给当前用户凭据存储，返回值不包含输入内容。
func (s *DownloadService) SaveHFToken(token string) tasks.ActionResult {
	return s.manager.SaveHFToken(token)
}

// ClearHFToken 只清除本应用配置，保留任务、断点及最终文件。
func (s *DownloadService) ClearHFToken() tasks.ActionResult { return s.manager.ClearHFToken() }

// SetConnections 仅更新选定任务的持久化上限，通知空闲主列表读取结果，不改变活动传输。
func (s *DownloadService) SetConnections(request tasks.ConnectionsRequest) tasks.ActionResult {
	defer s.window.EmitEvent("downloads:changed")
	return s.manager.SetConnections(request)
}

// Snapshot 保留单次脱敏查询入口；主列表订阅使用带版本的 ReadList，避免读取与推送乱序。
func (s *DownloadService) Snapshot() tasks.Snapshot { return s.manager.Snapshot() }

// ReadList 为启动和用户操作返回最新版本；连续进度由唯一后台循环限频推送。
func (s *DownloadService) ReadList() listSnapshot { return s.feed.read() }

// SetListHidden 仅调整主列表展示频率，不暂停下载；隐藏页降低非必要的序列化与绘制。
func (s *DownloadService) SetListHidden(hidden bool) { s.feed.setHidden(hidden) }

// Pause 等待唯一管理器停止并保存该任务；前端保持“暂停中”，直到收到正式结果。
func (s *DownloadService) Pause(id string) tasks.ActionResult { return s.manager.Pause(id) }

// Resume 仅恢复用户选中的暂停任务，校验和探测由绑定线程执行，不自动恢复其他记录。
func (s *DownloadService) Resume(id string) tasks.ActionResult { return s.manager.Resume(id) }

// Retry 接受失败任务身份；管理器保证不会新增任务或并发派发两次重试。
func (s *DownloadService) Retry(id string) tasks.ActionResult {
	// 详情窗口也能触发重试；主窗口在全失败时已停止轮询，需要一次通知重新读取真实状态。
	defer s.window.EmitEvent("downloads:changed")
	return s.manager.Retry(id)
}

// CopyDiagnostic 只将管理器生成的脱敏诊断写入系统剪贴板，失败时明确反馈，不复制原始记录。
func (s *DownloadService) CopyDiagnostic(id string) tasks.ActionResult {
	text, err := s.manager.Diagnostic(id)
	if err != nil {
		return tasks.ActionResult{Error: err.Error()}
	}
	if !s.app.Clipboard.SetText(text) {
		return tasks.ActionResult{Error: "未能写入剪贴板，请重试"}
	}
	return tasks.ActionResult{Notice: "诊断信息已复制（不含下载链接与凭据）。"}
}

// LocateCompleted 只接受完成任务身份，检查原文件后再调用 Shell；重复点击不会同时打开多个窗口。
func (s *DownloadService) LocateCompleted(id string) tasks.ActionResult {
	if !s.locating.CompareAndSwap(false, true) {
		return tasks.ActionResult{Error: "正在定位文件，请稍后再试"}
	}
	defer s.locating.Store(false)
	path, err := s.manager.CompletedFile(id)
	if err != nil {
		return tasks.ActionResult{Error: err.Error()}
	}
	// 系统定位在工作线程执行，网络路径或 Shell 响应缓慢时主窗口仍保持可操作。
	if err := revealFile(path); err != nil {
		return tasks.ActionResult{Error: err.Error()}
	}
	return tasks.ActionResult{Notice: "已请求在资源管理器中选中完成文件。"}
}

// ChooseDirectory 使用附着于主窗口的原生目录选择器；取消返回空值，由表单保留原输入。
func (s *DownloadService) ChooseDirectory(current string) (string, error) {
	return s.app.Dialog.OpenFile().SetTitle("选择下载保存目录").CanChooseFiles(false).CanChooseDirectories(true).
		CanCreateDirectories(true).SetDirectory(current).AttachToWindow(s.window).PromptForSingleSelection()
}

// requestClose 先确认再取消任务；确认框期间下载继续，重复关闭不会产生并发保存流程。
func (s *DownloadService) requestClose() {
	if !s.closing.CompareAndSwap(false, true) {
		return
	}
	if !s.manager.Busy() {
		go s.finishClose()
		return
	}
	dialog := s.app.Dialog.Question().SetTitle("退出 OpenTDM？").SetMessage("仍有下载或新增操作。确认后将停止传输并保存任务，下次启动不会自动下载。").AttachToWindow(s.window)
	dialog.AddButton("继续下载").SetAsCancel().SetAsDefault().OnClick(func() { s.closing.Store(false) })
	dialog.AddButton("保存并退出").OnClick(func() { go s.finishClose() })
	dialog.Show()
}

// finishClose 等待下载和写入完成；超时或保存失败保留窗口，让用户修正问题后再次关闭重试。
func (s *DownloadService) finishClose() {
	// 空闲列表不轮询；由原生退出入口主动唤醒反馈，避免保存失败后仍显示“就绪”。
	s.window.EmitEvent("downloads:shutdown")
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	if err := s.manager.Shutdown(ctx); err != nil {
		s.closing.Store(false)
		s.window.EmitEvent("downloads:changed")
		s.app.Dialog.Error().SetTitle("尚未退出").SetMessage(err.Error() + "。窗口已保留，请处理后再次关闭以重试保存。").AttachToWindow(s.window).Show()
		return
	}
	s.app.Quit()
}
