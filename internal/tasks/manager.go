package tasks

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"time"

	"opentdm/internal/diagnostics"
	"opentdm/internal/transfer"
)

type task struct {
	record     Record
	progress   *transfer.Progress
	lastBytes  int64
	speed      int64
	lastSample time.Time
	cancel     context.CancelFunc
	done       chan struct{}
	operation  string
	notice     string
}
type submission struct {
	fingerprint string
	done        chan struct{}
	result      AddResult
}
type Manager struct {
	mu                sync.Mutex
	store             *store
	engine            *transfer.Engine
	tasks             []*task
	submissions       map[string]*submission
	downloadDirectory string
	ctx               context.Context
	cancel            context.CancelFunc
	workers           sync.WaitGroup
	loopDone          chan struct{}
	stopOnce          sync.Once
	stopped           chan struct{}
	closing           bool
	active            int
	storageError      string
	shutdownSaved     bool
}

// New 打开独立任务库并恢复列表；上次活动和排队任务统一暂停，启动绝不自动请求下载源。
func New(dataDirectory, downloadDirectory string) (*Manager, error) {
	s, err := openStore(dataDirectory)
	if err != nil {
		return nil, err
	}
	records, err := s.load()
	if err != nil {
		s.close()
		return nil, err
	}
	if err := os.MkdirAll(downloadDirectory, 0o700); err != nil {
		s.close()
		return nil, err
	}
	ctx, cancel := context.WithCancel(context.Background())
	m := &Manager{store: s, engine: transfer.New(), downloadDirectory: downloadDirectory, submissions: make(map[string]*submission), ctx: ctx, cancel: cancel, stopped: make(chan struct{})}
	// 启动核对实际分块但不联网；继续时再次核对，防止暂停期间外部移动文件。
	for _, record := range records {
		if err := m.loadRecord(record); err != nil {
			cancel()
			s.close()
			return nil, err
		}
	}
	return m, nil
}

// loadRecord 拒绝非法任务身份和区间；不允许持久化数据构造任意临时目录。
func (m *Manager) loadRecord(record Record) error {
	if !safeID.MatchString(record.ID) || !filepath.IsAbs(record.Directory) || validFilename(record.Meta.Filename) != nil || record.Meta.Size <= 0 {
		return errors.New("任务库包含无效的任务标识、保存位置或文件信息")
	}
	for _, existing := range m.tasks {
		if existing.record.ID == record.ID || existing.record.Submission == record.Submission {
			return errors.New("任务库包含重复任务")
		}
	}
	var end int64
	for _, chunk := range record.Chunks {
		if chunk.Start != end || chunk.End < chunk.Start || chunk.End >= record.Meta.Size || chunk.Downloaded < 0 || chunk.Downloaded > chunk.End-chunk.Start+1 {
			return errors.New("任务库分块区间不完整或进度越界")
		}
		end = chunk.End + 1
	}
	if end != record.Meta.Size || len(record.Chunks) > 32 {
		return errors.New("任务库分块数量或总长度错误")
	}
	// 旧进程的运行状态不能跨重启继续成立；失败原因和完成状态保持原事实。
	switch record.State {
	case "queued", "downloading", "merging":
		record.State = "paused"
	case "paused", "failed", "completed":
	default:
		return errors.New("任务库包含未知任务状态")
	}
	// 版本 1 的早期错误仍保留；展示前再次脱敏，新增可选字段缺失时不猜测历史阶段。
	record.Error = diagnostics.ForSource(record.Error, record.URL)
	item := &task{record: record, progress: transfer.RestoreProgress(record.Chunks)}
	if record.State != "completed" {
		if err := m.reconcile(item); err != nil {
			// 单任务磁盘异常不阻止其他任务加载；不展示未经证实的已下载量。
			item.notice = publicError(err)
			item.progress = transfer.NewProgress(record.Meta)
		}
	}
	m.tasks = append(m.tasks, item)
	entry := &submission{fingerprint: record.Fingerprint, done: make(chan struct{}), result: AddResult{ID: record.ID}}
	close(entry.done)
	m.submissions[record.Submission] = entry
	return nil
}

// Add 异步绑定可等待网络探测，但不占用 UI 线程；相同提交键的并发调用共用一个结果。
func (m *Manager) Add(request AddRequest) AddResult {
	request.URL, request.Directory = strings.TrimSpace(request.URL), strings.TrimSpace(request.Directory)
	if len(request.Submission) < 8 || len(request.Submission) > 80 {
		return AddResult{Field: "form", Error: "提交标识无效，请重新打开新增窗口"}
	}
	if err := transfer.ValidateURL(request.URL); err != nil {
		return AddResult{Field: "url", Error: err.Error()}
	}
	if request.Filename != "" {
		if err := validFilename(request.Filename); err != nil {
			return AddResult{Field: "filename", Error: err.Error()}
		}
	}
	key := fingerprint(request)
	m.mu.Lock()
	// 幂等命中先返回已接收任务；网络绑定响应丢失后重发也不新建任务。
	if existing := m.submissions[request.Submission]; existing != nil {
		m.mu.Unlock()
		if existing.fingerprint != key {
			return AddResult{Field: "form", Error: "同一提交标识的内容已改变，请重新提交"}
		}
		<-existing.done
		return existing.result
	}
	if m.closing || m.storageError != "" {
		m.mu.Unlock()
		return AddResult{Field: "form", Error: "应用正在保存或任务库不可写，暂不能新增"}
	}
	entry := &submission{fingerprint: key, done: make(chan struct{})}
	m.submissions[request.Submission] = entry
	m.workers.Add(1)
	m.mu.Unlock()
	defer m.workers.Done()
	result := m.prepare(request)
	// 失败不保留幂等占位，允许修正输入；成功记录已经连同提交标识原子持久化。
	m.mu.Lock()
	entry.result = result
	if result.ID == "" {
		delete(m.submissions, request.Submission)
	}
	close(entry.done)
	m.mu.Unlock()
	return result
}

// prepare 在任务入队前确认目录、源文件信息和最终名称，失败不会留下可调度的半个任务。
func (m *Manager) prepare(request AddRequest) AddResult {
	directory, err := writableDirectory(request.Directory)
	if err != nil {
		return AddResult{Field: "directory", Error: publicError(err)}
	}
	meta, err := m.engine.Probe(m.ctx, request.URL)
	if err != nil {
		return AddResult{Field: "url", Error: "下载源校验失败：" + publicError(err)}
	}
	if request.Filename != "" {
		meta.Filename = request.Filename
	}
	if err := validFilename(meta.Filename); err != nil {
		return AddResult{Field: "filename", Error: "下载源文件名不可用，请填写新文件名：" + err.Error()}
	}
	var identity [16]byte
	if _, err := rand.Read(identity[:]); err != nil {
		return AddResult{Field: "form", Error: "无法生成任务标识"}
	}
	item := &task{record: Record{ID: hex.EncodeToString(identity[:]), Submission: request.Submission, Fingerprint: fingerprint(request), URL: request.URL, Directory: directory, Meta: meta, State: "queued"}, progress: transfer.NewProgress(meta)}
	// 检查冲突与预留目标在同一把锁下完成；最终文件发布时仍再由系统保证不覆盖。
	m.mu.Lock()
	defer m.mu.Unlock()
	if m.closing || m.storageError != "" {
		return AddResult{Field: "form", Error: "应用正在保存或任务库不可写，未创建任务"}
	}
	if err := m.checkTarget(item.record); err != nil {
		return AddResult{Field: "filename", Error: publicError(err)}
	}
	m.tasks = append(m.tasks, item)
	if err := m.saveLocked(); err != nil {
		m.tasks = m.tasks[:len(m.tasks)-1]
		return AddResult{Field: "form", Error: "任务保存失败，尚未开始下载：" + publicError(err)}
	}
	m.scheduleLocked()
	return AddResult{ID: item.record.ID}
}

// checkTarget 同时防止磁盘重名与应用内未完成任务重名；用户可修改名称或选择其他目录。
func (m *Manager) checkTarget(record Record) error {
	if _, err := os.Lstat(filepath.Join(record.Directory, record.Meta.Filename)); err == nil {
		return errors.New("目标文件已存在，请修改文件名或保存目录")
	} else if !errors.Is(err, os.ErrNotExist) {
		return err
	}
	key := targetKey(record.Directory, record.Meta.Filename)
	for _, item := range m.tasks {
		if item.record.State != "completed" && targetKey(item.record.Directory, item.record.Meta.Filename) == key {
			return errors.New("已有任务使用该文件名，请修改文件名或保存目录")
		}
	}
	return nil
}

// scheduleLocked 沿用最多三个并行任务；持锁预占槽位后启动，避免连续提交突破限制。
func (m *Manager) scheduleLocked() {
	if m.closing || m.storageError != "" {
		return
	}
	for _, item := range m.tasks {
		if m.active >= 3 {
			return
		}
		if item.record.State != "queued" {
			continue
		}
		// 空列表没有需要保存的进度；第一次调度才启动定时维护，避免空闲唤醒与线程开销。
		if m.loopDone == nil {
			m.loopDone = make(chan struct{})
			go m.maintain()
		}
		item.record.State, item.lastSample = "downloading", time.Now()
		item.lastBytes = downloadedBytes(item.progress)
		ctx, cancel := context.WithCancel(m.ctx)
		item.cancel, item.done = cancel, make(chan struct{})
		record := item.record
		m.active++
		m.workers.Go(func() { m.runTask(ctx, item, record) })
	}
}

// runTask 在引擎返回后才提交完成状态；保存失败保留分块，并阻止继续扩大下载工作。
func (m *Manager) runTask(ctx context.Context, item *task, record Record) {
	chunkDirectory := filepath.Join(m.store.directory, "chunks", record.ID)
	err := m.engine.Run(ctx, transfer.Job{URL: record.URL, Directory: record.Directory, Filename: record.Meta.Filename, ChunkDirectory: chunkDirectory, Meta: record.Meta, Progress: item.progress, Merging: func() {
		m.mu.Lock()
		// 暂停与合并交界以先取得管理锁者为准；取消后不得把“暂停中”覆盖为合并。
		if ctx.Err() == nil {
			item.record.State = "merging"
		}
		m.mu.Unlock()
	}})
	m.mu.Lock()
	defer m.mu.Unlock()
	defer close(item.done)
	cancelled := ctx.Err() != nil
	item.cancel()
	item.cancel = nil
	m.active--
	item.speed = 0
	// 局部取消用于暂停，全局取消用于退出；只有引擎真正停止后才能保存暂停事实。
	if err == nil {
		item.record.State = "completed"
		item.record.Error, item.record.ErrorStage, item.notice = "", "", ""
		item.record.ErrorAt, item.record.ErrorChunk, item.record.ErrorAttempts = time.Time{}, 0, 0
	} else if cancelled && !errors.Is(err, transfer.ErrCheckpoint) {
		item.record.State = "paused"
	} else {
		recordFailure(item, err)
	}
	if saveErr := m.saveLocked(); saveErr != nil {
		item.operation = "saveFailed"
		m.storageError = publicError(saveErr)
		m.cancel()
		return
	}
	item.operation = ""
	// 只删除当前新任务的内部临时块，最终文件和旧 TDM 数据不在清理范围内。
	if err == nil {
		_ = os.RemoveAll(chunkDirectory)
	}
	m.scheduleLocked()
}

// saveLocked 生成深拷贝快照后保存，避免 JSON 编码与分块线程共享可变切片。
func (m *Manager) saveLocked() error {
	records := make([]Record, 0, len(m.tasks))
	for _, item := range m.tasks {
		record := item.record
		record.Chunks = item.progress.Snapshot()
		records = append(records, record)
	}
	return m.store.save(records)
}

// maintain 每秒持久化活动任务并计算速度；没有活动任务时不重复写磁盘。
func (m *Manager) maintain() {
	defer close(m.loopDone)
	ticker := time.NewTicker(time.Second)
	defer ticker.Stop()
	for {
		select {
		case <-m.ctx.Done():
			return
		case now := <-ticker.C:
			m.mu.Lock()
			for _, item := range m.tasks {
				m.sampleLocked(item, now)
			}
			// 保存失败及时停止传输，保留窗口供用户修正磁盘问题后重试保存。
			if m.active > 0 {
				if err := m.saveLocked(); err != nil {
					m.storageError = publicError(err)
					m.cancel()
				}
			}
			m.mu.Unlock()
		}
	}
}

// sampleLocked 以实际写入增量计算速度；重下导致进度回退时不显示负速度。
func (m *Manager) sampleLocked(item *task, now time.Time) {
	var downloaded int64
	for _, chunk := range item.progress.Snapshot() {
		downloaded += chunk.Downloaded
	}
	if item.record.State == "downloading" && !item.lastSample.IsZero() {
		item.speed = max(0, int64(float64(downloaded-item.lastBytes)/now.Sub(item.lastSample).Seconds()))
	} else {
		item.speed = 0
	}
	item.lastBytes, item.lastSample = downloaded, now
}

// Snapshot 只暴露无凭据的界面数据，主窗口和详情共享同一个下载事实来源。
func (m *Manager) Snapshot() Snapshot {
	m.mu.Lock()
	defer m.mu.Unlock()
	view := Snapshot{Tasks: make([]TaskView, 0, len(m.tasks)), DefaultDirectory: m.downloadDirectory, StorageError: m.storageError, Closing: m.closing}
	for _, item := range m.tasks {
		// 主列表保留轻量汇总；完整分块只在 Details 中为单个选中任务生成。
		view.Tasks = append(view.Tasks, taskView(item, downloadedBytes(item.progress), item.progress.RetrySnapshot()))
	}
	return view
}

// Busy 包括仍在探测的新增操作；关闭确认期间不提前取消这些工作。
func (m *Manager) Busy() bool {
	m.mu.Lock()
	defer m.mu.Unlock()
	for _, item := range m.tasks {
		if item.operation != "" || item.record.State == "queued" || item.record.State == "downloading" || item.record.State == "merging" {
			return true
		}
	}
	for _, entry := range m.submissions {
		select {
		case <-entry.done:
		default:
			return true
		}
	}
	return false
}

// Shutdown 禁止新提交与调度，等待网络及合并线程退出再保存；失败或超时可重复调用，不能强杀。
func (m *Manager) Shutdown(ctx context.Context) error {
	m.mu.Lock()
	m.closing = true
	m.shutdownSaved = false
	m.cancel()
	loopDone := m.loopDone
	m.mu.Unlock()
	m.stopOnce.Do(func() {
		go func() {
			m.workers.Wait()
			if loopDone != nil {
				<-loopDone
			}
			close(m.stopped)
		}()
	})
	select {
	case <-ctx.Done():
		return errors.New("仍在等待下载与文件写入停止，请稍后重试关闭")
	case <-m.stopped:
	}
	m.mu.Lock()
	defer m.mu.Unlock()
	// 排队任务也在重启后暂停；不会因退出前未获得槽位而自动开始传输。
	for _, item := range m.tasks {
		if item.record.State == "queued" {
			item.record.State = "paused"
		}
	}
	if err := m.saveLocked(); err != nil {
		m.storageError = publicError(err)
		return fmt.Errorf("保存任务失败：%s", m.storageError)
	}
	m.storageError = ""
	m.shutdownSaved = true
	for _, item := range m.tasks {
		item.operation = ""
	}
	m.engine.Close()
	return nil
}

// Close 只能在成功 Shutdown 后释放数据锁，避免旧工作线程未结束时允许第二个实例写同一任务库。
func (m *Manager) Close() error {
	m.mu.Lock()
	defer m.mu.Unlock()
	// 停止协程不等于快照已落盘；保存失败时必须继续持锁，防止第二实例接管旧记录。
	if !m.shutdownSaved {
		return errors.New("任务尚未成功停止并保存，不能释放数据目录锁")
	}
	return m.store.close()
}
