// Package transfer 移植 TDM 修复版的 HTTP 分块、有限重试与短响应校验。
// 来源及 MIT 许可见 THIRD-PARTY-NOTICES.md；不包含原任务库或 BT 初始化。
package transfer

import (
	"sync"
)

type Metadata struct {
	Filename  string `json:"filename"`
	Size      int64  `json:"size"`
	Ranges    bool   `json:"ranges"`
	Validator string `json:"validator"`
}

type Chunk struct {
	Start      int64 `json:"start"`
	End        int64 `json:"end"`
	Downloaded int64 `json:"downloaded"`
	Complete   bool  `json:"complete"`
}

// Progress 把工作线程的可变字节计数与管理器快照隔离，避免界面读取发生数据竞争。
type Progress struct {
	mu      sync.Mutex
	chunks  []Chunk
	retries map[int]RetryStatus
	active  map[int]bool
}

// NewProgress 平均分配至多 32 个非空区间；余数分摊，防止原实现产生第 33 块。
func NewProgress(meta Metadata) *Progress {
	n := int64(1)
	if meta.Ranges {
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
