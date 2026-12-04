// Package transfer 移植 TDM 修复版的 HTTP 分块、有限重试与短响应校验。
// 来源及 MIT 许可见 THIRD-PARTY-NOTICES.md；不包含原任务库或 BT 初始化。
package transfer

import (
	"net/http"
	"strings"
	"sync"
)

type Metadata struct {
	Filename  string `json:"filename"`
	Size      int64  `json:"size"`
	Ranges    bool   `json:"ranges"`
	Validator string `json:"validator"`
	// FullResponse 标记新版完整响应策略，区分可能已跨请求混拼的无标记历史断点。
	FullResponse bool `json:"fullResponse,omitempty"`
}

// CanResume 只接受强 ETag 或合法 HTTP 日期，避免弱标签、畸形头和空值被当成可验证版本。
func (m Metadata) CanResume() bool {
	if !m.Ranges {
		return false
	}
	if len(m.Validator) >= 2 && strings.HasPrefix(m.Validator, `"`) && strings.HasSuffix(m.Validator, `"`) && !strings.ContainsAny(m.Validator, "\r\n") {
		// ETag 内部不能包含引号或控制字符；仅首尾带引号不足以证明是合法强标签。
		for _, value := range []byte(m.Validator[1 : len(m.Validator)-1]) {
			if value == '"' || value < 0x21 || value == 0x7f {
				return false
			}
		}
		return true
	}
	_, err := http.ParseTime(m.Validator)
	return err == nil
}

type Chunk struct {
	Start      int64 `json:"start"`
	End        int64 `json:"end"`
	Downloaded int64 `json:"downloaded"`
	Complete   bool  `json:"complete"`
}

// Progress 把工作线程的可变字节计数与管理器快照隔离，避免界面读取发生数据竞争。
type Progress struct {
	mu        sync.Mutex
	chunks    []Chunk
	retries   map[int]RetryStatus
	active    map[int]bool
	resources map[int]string
}

// NewProgress 只为可安全拼接的来源分块；无版本源单块完整读取，避免重试时混入不同版本。
func NewProgress(meta Metadata) *Progress {
	n := int64(1)
	if meta.CanResume() {
		n = min(32, meta.Size)
	}
	chunks := make([]Chunk, n)
	// 除法与余数避免 size*i 在超大文件时溢出；各区间首尾相接。
	var start int64
	for i := range chunks {
		size := meta.Size / n
		if int64(i) < meta.Size%n {
			size++
		}
		chunks[i] = Chunk{Start: start, End: start + size - 1}
		start += size
	}
	return &Progress{chunks: chunks}
}

// RestoreProgress 复制持久化状态，防止管理器与下载线程共享切片底层存储。
func RestoreProgress(chunks []Chunk) *Progress {
	return &Progress{chunks: append([]Chunk(nil), chunks...)}
}

// Snapshot 返回独立分块快照；调用者可序列化或累计进度而不阻塞后续传输。
func (p *Progress) Snapshot() []Chunk {
	p.mu.Lock()
	defer p.mu.Unlock()
	return append([]Chunk(nil), p.chunks...)
}

// set 更新指定分块的事实，仅在写入磁盘成功后推进计数；无 Range 重试可归零。
func (p *Progress) set(index int, chunk Chunk) {
	p.mu.Lock()
	p.chunks[index] = chunk
	p.mu.Unlock()
}
