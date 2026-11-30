//go:build diagnostics

package main

import (
	"encoding/json"
	"os"
	"path/filepath"
	"runtime"
	"runtime/pprof"
	"time"
)

// init 仅在诊断构建中读取自然运行后的堆分布，不强制 GC；普通发布构建完全不包含此代码。
func init() {
	go func() {
		time.Sleep(20 * time.Second)
		root, err := projectRoot()
		if err != nil {
			return
		}
		directory := filepath.Join(root, "artifacts", "ticket-02", "memory-diagnostics", time.Now().Format("20060102-150405"))
		if os.MkdirAll(directory, 0o700) != nil {
			return
		}
		var stats runtime.MemStats
		runtime.ReadMemStats(&stats)
		// 先记录统计再采集分析文件，区分产品内存与诊断本身的分配。
		data, err := json.MarshalIndent(map[string]any{"pid": os.Getpid(), "stats": stats, "forcedGC": false}, "", "  ")
		if err == nil {
			_ = os.WriteFile(filepath.Join(directory, "memory.json"), data, 0o600)
		}
		file, err := os.Create(filepath.Join(directory, "heap.pprof"))
		if err != nil {
			return
		}
		defer file.Close()
		_ = pprof.WriteHeapProfile(file)
	}()
}
