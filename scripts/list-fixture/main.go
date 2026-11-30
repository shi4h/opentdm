// 本工具通过正式管理器和真实 HTTP 请求准备列表验收数据，不直接伪造任务记录或进度。
package main

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"time"

	"opentdm/internal/tasks"
)

// waitState 等待单个任务达到真实引擎状态，超时终止准备，避免用错误数据继续界面验收。
func waitState(manager *tasks.Manager, id string, ready func(tasks.TaskView) bool) {
	deadline := time.Now().Add(20 * time.Second)
	for time.Now().Before(deadline) {
		for _, task := range manager.Snapshot().Tasks {
			if task.ID == id && ready(task) {
				return
			}
		}
		time.Sleep(20 * time.Millisecond)
	}
	panic("任务未达到验收准备状态：" + id)
}

// add 只提交到指定隔离目录；真实探测被拒绝时停止准备，不把失败提交当作列表中的失败任务。
func add(manager *tasks.Manager, request tasks.AddRequest) string {
	result := manager.Add(request)
	if result.Error != "" {
		panic(result.Error)
	}
	return result.ID
}

// main 接受新 profile 的 app-data 和运行中的 details-fixture 地址，完成后安全退出并释放锁供 GUI 打开。
func main() {
	if len(os.Args) != 3 {
		panic("用法：list-fixture <新 app-data 绝对路径> <测试源地址>")
	}
	data, source := os.Args[1], os.Args[2]
	if !filepath.IsAbs(data) {
		panic("必须指定绝对路径")
	}
	if _, err := os.Stat(data); !os.IsNotExist(err) {
		panic("准备目录必须尚不存在")
	}
	directory := filepath.Join(data, "验收文件 $HOME,中文")
	if err := os.MkdirAll(directory, 0700); err != nil {
		panic(err)
	}
	manager, err := tasks.New(data, directory)
	if err != nil {
		panic(err)
	}
	// 多条小文件都经过实际探测、分块和合并；最后一个使用容易被命令行误解的合法名称。
	for index := range 28 {
		name := fmt.Sprintf("列表验收-%02d.bin", index+1)
		if index == 27 {
			name = "中文 $HOME,%TEMP% 文件.bin"
		}
		id := add(manager, tasks.AddRequest{Submission: name, URL: source + "/small.bin", Directory: directory, Filename: name})
		waitState(manager, id, func(task tasks.TaskView) bool { return task.State == "completed" })
	}
	// 暂停源仍由外部服务提供，GUI 可继续操作；等待真实字节到达后才暂停。
	id := add(manager, tasks.AddRequest{Submission: "fixture-paused", URL: source + "/large.bin", Directory: directory, Filename: "待继续的真实下载.bin"})
	waitState(manager, id, func(task tasks.TaskView) bool { return task.Downloaded > 0 })
	if result := manager.Pause(id); result.Error != "" {
		panic(result.Error)
	}
	// 探测成功而正文拒绝，保证生成的是实际传输失败记录，且没有凭空写入错误状态。
	denied := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Header.Get("Range") != "bytes=0-0" {
			w.WriteHeader(http.StatusForbidden)
			return
		}
		w.Header().Set("Content-Range", "bytes 0-0/65536")
		w.Header().Set("Content-Length", "1")
		w.WriteHeader(http.StatusPartialContent)
		_, _ = w.Write([]byte{1})
	}))
	defer denied.Close()
	id = add(manager, tasks.AddRequest{Submission: "fixture-failed", URL: denied.URL + "/denied.bin", Directory: directory, Filename: "访问拒绝.bin"})
	waitState(manager, id, func(task tasks.TaskView) bool { return task.State == "failed" })
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	if err := manager.Shutdown(ctx); err != nil {
		panic(err)
	}
	if err := json.NewEncoder(os.Stdout).Encode(manager.Snapshot()); err != nil {
		panic(err)
	}
	if err := manager.Close(); err != nil {
		panic(err)
	}
}
