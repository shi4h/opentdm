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

	"opentdm/internal/credentials"
	"opentdm/internal/diagnostics"
	"opentdm/internal/huggingface"
	"opentdm/internal/transfer"
)

type task struct {
	record             Record
	progress           *transfer.Progress
	lastBytes          int64
	speed              int64
	lastSample         time.Time
	cancel             context.CancelFunc
	done               chan struct{}
	operation          string
	pause              *pauseFlight
	removal            *removalFlight
	notice             string
	runningConnections int
}
type submission struct {
	fingerprint string
	done        chan struct{}
	result      AddResult
}
type Manager struct {
	mu                 sync.Mutex
	store              *store
	engine             *transfer.Engine
	hf                 *huggingface.Client
	vault              *credentials.Vault
	tasks              []*task
	submissions        map[string]*submission
	downloadDirectory  string
	ctx                context.Context
	cancel             context.CancelFunc
	workers            sync.WaitGroup
	loopDone           chan struct{}
	stopOnce           sync.Once
	stopped            chan struct{}
	closing            bool
	active             int
	storageError       string
	shutdownSaved      bool
	addSlots           chan struct{}
	batchPending       int
	batchFlights       map[string]*batchFlight
	controlBatches     int
	deletedIDs         map[string]bool
	deletedSubmissions map[string]bool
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
	// 普通请求、HF 元数据和重定向共用受限 Transport，不能各自得到一套全局额度。
	httpClient := transfer.NewHTTPClient()
	m := &Manager{store: s, engine: transfer.NewWithClient(httpClient), downloadDirectory: downloadDirectory, submissions: make(map[string]*submission), ctx: ctx, cancel: cancel, stopped: make(chan struct{})}
	m.addSlots = make(chan struct{}, MaxAddPreparations)
	m.deletedIDs, m.deletedSubmissions = make(map[string]bool), make(map[string]bool)
	for _, receipt := range s.deleted {
		m.deletedIDs[receipt.ID], m.deletedSubmissions[receipt.Submission] = true, true
	}
	m.vault = credentials.New(dataDirectory)
	m.hf = huggingface.New(m.vault.Read, httpClient)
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
	// 早期记录没有并发字段，按已确认的八路加载；非法非零值不能静默变成无界工作。
	if record.Connections == 0 {
		record.Connections = transfer.DefaultConnections
	}
	if record.Connections < 1 || record.Connections > transfer.MaxConnections {
		return errors.New("任务库中的并发设置无效，已保留原记录")
	}
	if !safeID.MatchString(record.ID) || !filepath.IsAbs(record.Directory) || validFilename(record.Meta.Filename) != nil || record.Meta.Size <= 0 {
		return errors.New("任务库包含无效的任务标识、保存位置或文件信息")
	}
	// 只验证显式保存的 HF 身份；旧 URL 任务不依据当前 main 自动补身份或迁移断点。
	if record.HuggingFace != nil {
		if err := record.HuggingFace.Validate(); err != nil {
			return err
		}
		if record.HuggingFace.Size != record.Meta.Size || record.URL != record.HuggingFace.URL() {
			return errors.New("任务库中的 HF 来源与目标信息不一致")
		}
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
	if record.Removing {
		// 崩溃可能发生在清理了一部分分块之后；待删除记录禁止恢复下载，只允许用户重试删除。
		item.operation, item.notice = "removeFailed", "上次删除未完成；请重试删除以完成临时块清理。最终文件会保留。"
	} else if record.State != "completed" {
		if err := m.reconcile(item); err != nil {
			// 磁盘异常不阻止其他任务加载；保留旧区间身份，不能因新版单块策略重新切割历史布局。
			item.notice = publicError(err)
			chunks := append([]transfer.Chunk(nil), record.Chunks...)
			for index := range chunks {
				chunks[index].Downloaded, chunks[index].Complete = 0, false
			}
			item.progress = transfer.RestoreProgress(chunks)
		}
		// 读取历史无版本分块只标记风险，不按新布局重切；恢复时仍须经过同一安全检查。
		if err := transfer.ValidateRecovery(record.Meta, item.progress.Snapshot()); err != nil {
			item.notice = publicError(err)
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
	// 固定本次提交的可选配置，后续网络等待不能依赖调用者复用的指针值。
	if request.Connections != nil {
		value := *request.Connections
		request.Connections = &value
	}
	request.URL, request.Directory = strings.TrimSpace(request.URL), strings.TrimSpace(request.Directory)
	if len(request.Submission) < 8 || len(request.Submission) > 80 {
		return AddResult{Field: "form", Error: "提交标识无效，请重新打开新增窗口"}
	}
	if err := transfer.ValidateURL(request.URL); err != nil {
		return AddResult{Field: "url", Error: err.Error()}
	}
	if request.Connections != nil && (*request.Connections < 1 || *request.Connections > transfer.MaxConnections) {
		return AddResult{Field: "connections", Error: "并发数必须是 1～32 的整数"}
	}
	if request.Filename != "" {
		if err := validFilename(request.Filename); err != nil {
			return AddResult{Field: "filename", Error: err.Error()}
		}
	}
	key := fingerprint(request)
	m.mu.Lock()
	if m.deletedSubmissions[request.Submission] {
		m.mu.Unlock()
		return AddResult{Field: "form", Error: "该提交对应的任务已删除；需要重新下载时请创建新一批或新的单项提交"}
	}
	// 幂等命中先返回已接收任务；网络绑定响应丢失后重发也不新建任务。
	if existing := m.submissions[request.Submission]; existing != nil {
		m.mu.Unlock()
		if existing.fingerprint != key {
			return AddResult{Field: "form", Error: "同一提交标识的内容已改变，请重新提交"}
		}
		<-existing.done
		m.mu.Lock()
		result := m.confirmAddLocked(existing.result)
		m.mu.Unlock()
		return result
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
	// 所有新增入口共用准备额度，重复提交先命中上面的幂等回执，不额外占用网络探测位置。
	var result AddResult
	select {
	case m.addSlots <- struct{}{}:
		if m.ctx.Err() != nil {
			result = AddResult{Field: "form", Error: "应用正在退出，尚未创建任务"}
		} else {
			result = m.prepare(request)
		}
		<-m.addSlots
	case <-m.ctx.Done():
		result = AddResult{Field: "form", Error: "应用正在退出，尚未创建任务"}
	}
	// 失败不保留幂等占位，允许修正输入；成功记录已经连同提交标识原子持久化。
	m.mu.Lock()
	// 删除可能在 prepare 返回与回执完成之间开始：对调用者拒绝陈旧成功，但保留原提交占位直到真正删除。
	confirmed := m.confirmAddLocked(result)
	entry.result = result
	if result.ID == "" {
		delete(m.submissions, request.Submission)
	}
	close(entry.done)
	m.mu.Unlock()
	return confirmed
}

// prepare 在任务入队前确认目录、源文件信息和最终名称，失败不会留下可调度的半个任务。
func (m *Manager) prepare(request AddRequest) AddResult {
	directory, err := writableDirectory(request.Directory)
	if err != nil {
		return AddResult{Field: "directory", Error: publicError(err)}
	}
	identity, meta, err := m.hf.Prepare(m.ctx, request.URL, m.engine)
	if err == nil && identity == nil {
		meta, err = m.engine.Probe(m.ctx, request.URL)
	}
	if err != nil {
		return AddResult{Field: "url", Error: "下载源校验失败：" + publicError(err)}
	}
	if request.Filename != "" {
		meta.Filename = request.Filename
	}
	if err := validFilename(meta.Filename); err != nil {
		return AddResult{Field: "filename", Error: "下载源文件名不可用，请填写新文件名：" + err.Error()}
	}
	var taskIdentity [16]byte
	if _, err := rand.Read(taskIdentity[:]); err != nil {
		return AddResult{Field: "form", Error: "无法生成任务标识"}
	}
	item := &task{record: Record{ID: hex.EncodeToString(taskIdentity[:]), Submission: request.Submission, Fingerprint: fingerprint(request), URL: request.URL, Directory: directory, Meta: meta, State: "queued", HuggingFace: identity}, progress: transfer.NewProgress(meta)}
	item.record.Connections = transfer.DefaultConnections
	if request.Connections != nil {
		item.record.Connections = *request.Connections
	}
	if identity != nil {
		item.record.URL = identity.URL()
		item.notice = "已固定 HuggingFace 文件版本：" + identity.Commit[:12]
	}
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
		if (item.record.State != "completed" || item.record.Removing) && targetKey(item.record.Directory, item.record.Meta.Filename) == key {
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
		// 批量控制先保留整组操作意图；槽位释放时不得绕过尚未完成的暂停或恢复校验。
		if item.record.State != "queued" || item.operation != "" || item.record.Removing {
			continue
		}
		// 空列表没有需要保存的进度；第一次调度才启动定时维护，避免空闲唤醒与线程开销。
		if m.loopDone == nil {
			m.loopDone = make(chan struct{})
			go m.maintain()
		}
		item.record.State, item.lastSample = "downloading", time.Now()
		item.runningConnections = item.record.Connections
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
	job := transfer.Job{ID: record.ID, URL: record.URL, Directory: record.Directory, Filename: record.Meta.Filename, ChunkDirectory: chunkDirectory, Meta: record.Meta, Progress: item.progress, Connections: record.Connections, Merging: func() {
		m.mu.Lock()
		// 暂停与合并交界以先取得管理锁者为准；取消后不得把“暂停中”覆盖为合并。
		if ctx.Err() == nil {
			item.record.State = "merging"
		}
		m.mu.Unlock()
	}}
	// 任务仍由同一个引擎落盘和发布，来源仅负责身份与临时地址，可信摘要沿合并流计算。
	if record.HuggingFace != nil {
		job.Source = m.hf.Open(*record.HuggingFace)
		job.ExpectedSHA256 = record.HuggingFace.SHA256()
	}
	err := m.engine.Run(ctx, job)
	m.mu.Lock()
	defer m.mu.Unlock()
	defer close(item.done)
	cancelled := ctx.Err() != nil
	item.cancel()
	item.cancel = nil
	m.active--
	item.speed = 0
	item.runningConnections = 0
	// 局部取消用于暂停，全局取消用于退出；只有引擎真正停止后才能保存暂停事实。
	if err == nil {
		item.record.State = "completed"
		item.record.Error, item.record.ErrorStage, item.notice = "", "", ""
		item.record.ErrorAt, item.record.ErrorChunk, item.record.ErrorAttempts = time.Time{}, 0, 0
		item.record.ErrorAttemptLimit = 0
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
	// 暂停回执要等到这里的保存完成；由共用等待者释放身份，防止回执前被继续抢占。
	if item.operation != "pausing" && !item.record.Removing {
		item.operation = ""
	}
	// 只删除当前新任务的内部临时块，最终文件和旧 TDM 数据不在清理范围内。
	if err == nil && !item.record.Removing {
		// 完成后也沿用相同的所有权检查，不能通过历史自动清理分支绕过目录链接保护。
		if cleanupErr := m.cleanTaskChunks(item); cleanupErr != nil {
			item.notice = "最终文件已完成，临时块清理失败：" + publicError(cleanupErr)
		}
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
	if m.batchPending > 0 || m.controlBatches > 0 {
		return true
	}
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
		if item.record.Removing {
			item.operation = "removeFailed"
		}
	}
	m.engine.Close()
	m.hf.Close()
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
