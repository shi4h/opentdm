// 仅清理已核验的本轮性能 profile；使用正式任务删除逻辑，不递归删除任意路径或最终文件。
package main

import (
	"context"
	"encoding/json"
	"flag"
	"fmt"
	"os"
	"path/filepath"
	"regexp"
	"strings"
	"time"

	"opentdm/internal/tasks"
)

// main 先核对专属 profile 与无链接的实际路径，再只删除其中的 performance.bin 任务及内部分块。
func main() {
	profile := flag.String("profile", "", "已核验的性能 profile")
	flag.Parse()
	if !regexp.MustCompile(`^v1-08-(active|endurance|short-[0-9]+)-[0-9]+$`).MatchString(*profile) {
		panic("非本轮性能 profile")
	}
	root, err := os.Getwd()
	if err != nil {
		panic(err)
	}
	if _, err := os.Stat(filepath.Join(root, "docs", "specs", "download-v1.md")); err != nil {
		panic(err)
	}
	data := filepath.Join(root, "artifacts", *profile, "app-data")
	actual, err := filepath.EvalSymlinks(data)
	if err != nil || !strings.EqualFold(actual, data) {
		panic("清理路径所有权验证失败")
	}
	m, err := tasks.New(data, filepath.Join(data, "downloads"))
	if err != nil {
		panic(err)
	}
	var ids []string
	for _, task := range m.Snapshot().Tasks {
		if task.Filename != "performance.bin" || task.State != "paused" {
			panic("出现非预期任务，停止清理")
		}
		ids = append(ids, task.ID)
	}
	var result tasks.BatchControlResult
	if len(ids) > 0 {
		result = m.ControlBatch(tasks.BatchControlRequest{Action: "Remove", IDs: ids})
	}
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	if err := m.Shutdown(ctx); err != nil {
		panic(err)
	}
	if err := m.Close(); err != nil {
		panic(err)
	}
	if result.Error != "" {
		panic(result.Error)
	}
	for _, item := range result.Items {
		if item.Error != "" {
			panic(item.Error)
		}
	}
	encoded, _ := json.Marshal(map[string]any{"profile": *profile, "removedTasks": len(ids), "remainingTasks": len(m.Snapshot().Tasks), "finalFilesPreserved": true})
	fmt.Println(string(encoded))
}
