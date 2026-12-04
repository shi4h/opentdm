package tasks

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"regexp"
	"strings"
	"sync"

	"opentdm/internal/diagnostics"
	"opentdm/internal/transfer"
)

const MaxBatchItems = 100
const MaxBatchBytes = 256 * 1024
const MaxBatchURLBytes = 8 * 1024
const MaxAddPreparations = 4
const MaxConcurrentBatches = 4

type batchFlight struct {
	done   chan struct{}
	result BatchAddResult
}

// cloneBatchResult 为重复调用返回独立结果切片，避免调用方修改回执影响另一等待者。
func cloneBatchResult(result BatchAddResult) BatchAddResult {
	result.Items = append([]BatchItemResult(nil), result.Items...)
	return result
}

var batchKeyPattern = regexp.MustCompile(`^[A-Za-z0-9_-]{8,80}$`)

type BatchItem struct {
	Key         string `json:"key"`
	URL         string `json:"url"`
	Filename    string `json:"filename,omitempty"`
	Directory   string `json:"directory,omitempty"`
	Connections *int   `json:"connections,omitempty"`
}
type BatchAddRequest struct {
	BatchID     string      `json:"batchID"`
	Directory   string      `json:"directory"`
	Connections *int        `json:"connections,omitempty"`
	Items       []BatchItem `json:"items"`
}
type BatchItemResult struct {
	Key      string `json:"key"`
	Index    int    `json:"index"`
	ID       string `json:"id"`
	Filename string `json:"filename"`
	Field    string `json:"field"`
	Error    string `json:"error"`
}
type BatchAddResult struct {
	Items    []BatchItemResult `json:"items"`
	Accepted int               `json:"accepted"`
	Rejected int               `json:"rejected"`
	Field    string            `json:"field"`
	Error    string            `json:"error"`
}

// freezeBatch 先验证整个信封并复制可变输入，再启动任何工作；超限或重复条目标识不能产生部分副作用。
func freezeBatch(request BatchAddRequest) (BatchAddRequest, error) {
	if !batchKeyPattern.MatchString(request.BatchID) || len(request.Items) == 0 || len(request.Items) > MaxBatchItems {
		return request, errors.New("批次标识无效，或条目数不在 1～100 范围内")
	}
	request.Directory = strings.TrimSpace(request.Directory)
	if request.Connections != nil {
		value := *request.Connections
		request.Connections = &value
	}
	request.Items = append([]BatchItem(nil), request.Items...)
	seen := make(map[string]bool, len(request.Items))
	total := len(request.Directory)
	for index := range request.Items {
		item := &request.Items[index]
		if !batchKeyPattern.MatchString(item.Key) || seen[item.Key] {
			return request, errors.New("条目标识无效或重复，请重新准备批次")
		}
		seen[item.Key] = true
		item.URL, item.Directory = strings.TrimSpace(item.URL), strings.TrimSpace(item.Directory)
		if item.Connections != nil {
			value := *item.Connections
			item.Connections = &value
		}
		total += len(item.URL) + len(item.Directory) + len(item.Filename)
		if total > MaxBatchBytes {
			return request, errors.New("批量输入总长度不能超过 256 KiB")
		}
	}
	return request, nil
}

// batchSubmission 派生长度固定的单项提交键，已接收任务沿用原存储与重启幂等机制，不额外维护批次库。
func batchSubmission(batchID, key string) string {
	digest := sha256.Sum256([]byte(batchID + "\x00" + key))
	return "batch-" + hex.EncodeToString(digest[:])
}

// batchItemRequest 统一普通批次与单项修正的实际参数，幂等比较不能因入口不同而产生歧义。
func batchItemRequest(request BatchAddRequest, item BatchItem) AddRequest {
	directory, connections := request.Directory, request.Connections
	if item.Directory != "" {
		directory = item.Directory
	}
	if item.Connections != nil {
		connections = item.Connections
	}
	return AddRequest{Submission: batchSubmission(request.BatchID, item.Key), URL: item.URL, Directory: directory, Filename: item.Filename, Connections: connections}
}

// stoppedBatchLocked 退出期间只返回已持久接收的事实，不把重复请求中的已接收任务伪报成未创建。
func (m *Manager) stoppedBatchLocked(request BatchAddRequest) BatchAddResult {
	result := BatchAddResult{Items: make([]BatchItemResult, len(request.Items))}
	for index, item := range request.Items {
		row := BatchItemResult{Key: item.Key, Index: index, Field: "form", Error: "应用正在退出或任务库不可写，此条目尚未创建"}
		input := batchItemRequest(request, item)
		for _, task := range m.tasks {
			if task.record.Submission != input.Submission {
				continue
			}
			if task.record.Removing {
				row.Error = "该任务正在删除，不能再次接收原提交"
			} else if task.record.Fingerprint == fingerprint(input) {
				row.ID, row.Filename, row.Field, row.Error = task.record.ID, task.record.Meta.Filename, "", ""
			} else {
				row.Error = "同一条目标识的内容已改变，原任务已保留"
			}
			break
		}
		result.Items[index] = row
		if row.ID != "" {
			result.Accepted++
		} else {
			result.Rejected++
		}
	}
	return result
}

// addBatchItem 复用单项校验、目标保护和持久化；单独修正的覆盖项只影响该条目。
func (m *Manager) addBatchItem(request BatchAddRequest, index int) BatchItemResult {
	item := request.Items[index]
	result := BatchItemResult{Key: item.Key, Index: index}
	if len(item.URL) > MaxBatchURLBytes {
		result.Field, result.Error = "url", "单条下载链接不能超过 8 KiB"
		return result
	}
	added := m.Add(batchItemRequest(request, item))
	result.ID, result.Field = added.ID, added.Field
	// 回执不包含原始 URL；即使底层仅回显查询值，也在各条目来源边界再次脱敏并限制错误长度。
	clean := []rune(diagnostics.ForSource(added.Error, item.URL))
	if len(clean) > 2048 {
		clean = append(clean[:2048], '…')
	}
	result.Error = string(clean)
	if result.ID != "" {
		m.mu.Lock()
		if task := m.findLocked(result.ID); task != nil {
			result.Filename = task.record.Meta.Filename
		}
		m.mu.Unlock()
	}
	return result
}

// AddBatch 有界处理全部输入并按原顺序返回，部分失败不回滚已保存任务；关闭表单不取消这次调用。
func (m *Manager) AddBatch(request BatchAddRequest) BatchAddResult {
	request, err := freezeBatch(request)
	if err != nil {
		return BatchAddResult{Field: "urls", Error: err.Error()}
	}
	if request.Connections != nil && (*request.Connections < 1 || *request.Connections > transfer.MaxConnections) {
		return BatchAddResult{Field: "connections", Error: "并发数必须是 1～32 的整数"}
	}
	// 同一份在途批次共用一次执行，不能让重发先报拒绝后，原调用又在后台创建该条目。
	encoded, _ := json.Marshal(request)
	digest := sha256.Sum256(encoded)
	flightKey := hex.EncodeToString(digest[:])
	m.mu.Lock()
	if flight := m.batchFlights[flightKey]; flight != nil {
		m.mu.Unlock()
		<-flight.done
		return m.confirmBatchResult(flight.result)
	}
	if m.closing || m.storageError != "" {
		result := m.stoppedBatchLocked(request)
		m.mu.Unlock()
		return result
	}
	if m.batchPending >= MaxConcurrentBatches {
		m.mu.Unlock()
		return BatchAddResult{Field: "form", Error: "正在处理其他批次，请稍后重试；已接收任务仍保留"}
	}
	if m.batchFlights == nil {
		m.batchFlights = make(map[string]*batchFlight)
	}
	flight := &batchFlight{done: make(chan struct{})}
	m.batchFlights[flightKey] = flight
	m.batchPending++
	m.workers.Add(1)
	m.mu.Unlock()
	defer func() {
		m.mu.Lock()
		m.batchPending--
		delete(m.batchFlights, flightKey)
		close(flight.done)
		m.mu.Unlock()
		m.workers.Done()
	}()
	result := BatchAddResult{Items: make([]BatchItemResult, len(request.Items))}
	queue := make(chan int, len(request.Items))
	for index := range request.Items {
		queue <- index
	}
	close(queue)
	// 每个批次只创建四个执行者，新增准备仍受到管理器级四个名额约束，不能多开批次绕过。
	var workers sync.WaitGroup
	for range min(MaxAddPreparations, len(request.Items)) {
		workers.Go(func() {
			for index := range queue {
				result.Items[index] = m.addBatchItem(request, index)
			}
		})
	}
	workers.Wait()
	for _, item := range result.Items {
		if item.ID != "" {
			result.Accepted++
		} else {
			result.Rejected++
		}
	}
	flight.result = cloneBatchResult(result)
	return m.confirmBatchResult(result)
}
