// hf-validation 仅验证公开小文件与候选协议，不接入桌面应用，也不读取用户 HuggingFace 凭据。
package main

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"io"
	"net/http"
	"net/http/httptrace"
	"net/url"
	"os"
	"path/filepath"
	"strings"
	"sync/atomic"
	"time"

	"opentdm/internal/diagnostics"
	"opentdm/internal/transfer"
)

const publicRepo = "hf-internal-testing/tiny-random-bert"
const publicFile = "pytorch_model.bin"

type modelInfo struct {
	SHA      string `json:"sha"`
	Siblings []struct {
		Name string `json:"rfilename"`
		Size int64  `json:"size"`
		LFS  *struct {
			SHA256 string `json:"sha256"`
			Size   int64  `json:"size"`
		} `json:"lfs"`
	} `json:"siblings"`
}

type publicEvidence struct {
	Mode           string            `json:"mode,omitempty"`
	Revalidated    bool              `json:"revalidated,omitempty"`
	At             time.Time         `json:"at"`
	Repository     string            `json:"repository"`
	Filename       string            `json:"filename"`
	Commit         string            `json:"commit,omitempty"`
	ExpectedSize   int64             `json:"expectedSize,omitempty"`
	ExpectedSHA256 string            `json:"expectedSHA256,omitempty"`
	ActualSHA256   string            `json:"actualSHA256,omitempty"`
	ActualSize     int64             `json:"actualSize,omitempty"`
	Probe          transfer.Metadata `json:"probe"`
	RedirectHost   string            `json:"redirectHost,omitempty"`
	RedirectStatus int               `json:"redirectStatus,omitempty"`
	OriginCommit   string            `json:"originCommit,omitempty"`
	OriginETag     string            `json:"originETag,omitempty"`
	Requests       int64             `json:"engineRequests,omitempty"`
	Chunks         int               `json:"chunks"`
	Elapsed        string            `json:"elapsed"`
	Passed         bool              `json:"passed"`
	Error          string            `json:"error,omitempty"`
}

// getModelInfo 使用匿名 GET 获取可信预期大小与 LFS 摘要，限制元数据读取量，不加载本机 Token。
func getModelInfo(ctx context.Context) (modelInfo, error) {
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, "https://huggingface.co/api/models/"+publicRepo+"?blobs=true", nil)
	if err != nil {
		return modelInfo{}, err
	}
	resp, err := http.DefaultClient.Do(req)
	if err != nil {
		return modelInfo{}, err
	}
	defer resp.Body.Close()
	if resp.StatusCode != 200 {
		return modelInfo{}, fmt.Errorf("公开元数据 HTTP %d", resp.StatusCode)
	}
	// 元数据只为固定小型样本获取，绝不枚举并下载整个仓库。
	var info modelInfo
	err = json.NewDecoder(io.LimitReader(resp.Body, 2*1024*1024)).Decode(&info)
	return info, err
}

// inspectOrigin 只保存公开版本字段和重定向主机，短期签名地址及查询值不得写进证据。
func inspectOrigin(ctx context.Context, raw string, evidence *publicEvidence) error {
	client := &http.Client{CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }}
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, raw, nil)
	if err != nil {
		return err
	}
	req.Header.Set("Range", "bytes=0-0")
	req.Header.Set("Accept-Encoding", "identity")
	resp, err := client.Do(req)
	if err != nil {
		return err
	}
	defer resp.Body.Close()
	evidence.RedirectStatus, evidence.OriginCommit = resp.StatusCode, resp.Header.Get("X-Repo-Commit")
	evidence.OriginETag = resp.Header.Get("X-Linked-ETag")
	if location, err := url.Parse(resp.Header.Get("Location")); err == nil {
		evidence.RedirectHost = location.Hostname()
	}
	return nil
}

// runPublic 用正式 Probe、Run 与发布路径下载一个至多 4 MiB 的公开样本，并核对来源给出的摘要。
func runPublic(ctx context.Context, evidence *publicEvidence) error {
	info, err := getModelInfo(ctx)
	if err != nil {
		return err
	}
	if len(info.SHA) != 40 {
		return errors.New("没有可固定的完整 commit")
	}
	evidence.Commit = info.SHA
	for _, file := range info.Siblings {
		if file.Name == publicFile && file.LFS != nil {
			evidence.ExpectedSize, evidence.ExpectedSHA256 = file.LFS.Size, file.LFS.SHA256
		}
	}
	if evidence.ExpectedSize <= 0 || evidence.ExpectedSize > 4*1024*1024 || len(evidence.ExpectedSHA256) != 64 {
		return errors.New("样本没有有效的小文件大小与 LFS SHA-256")
	}
	// 固定版本防止默认分支变化；download 参数为官方文件下载入口，不携带任何账户凭据。
	raw := "https://huggingface.co/" + publicRepo + "/resolve/" + info.SHA + "/" + publicFile + "?download=true"
	if err := inspectOrigin(ctx, raw, evidence); err != nil {
		return err
	}
	var requests atomic.Int64
	ctx = httptrace.WithClientTrace(ctx, &httptrace.ClientTrace{WroteRequest: func(httptrace.WroteRequestInfo) { requests.Add(1) }})
	defer func() { evidence.Requests = requests.Load() }()
	engine := transfer.New()
	defer engine.Close()
	meta, err := engine.Probe(ctx, raw)
	if err != nil {
		return fmt.Errorf("正式引擎探测：%w", err)
	}
	evidence.Probe = meta
	if meta.Size != evidence.ExpectedSize {
		return errors.New("探测大小与仓库元数据不一致")
	}
	if err := os.MkdirAll(".cache/hf-validation", 0700); err != nil {
		return err
	}
	directory, err := os.MkdirTemp(".cache/hf-validation", "public-")
	if err != nil {
		return err
	}
	// 测试文件与真实任务完全隔离，使用独占临时目录，不覆盖任何现有下载。
	job := transfer.Job{ID: "hf-public-validation", URL: raw, Directory: directory, Filename: publicFile,
		ChunkDirectory: filepath.Join(directory, "chunks"), Meta: meta, Progress: transfer.NewProgress(meta)}
	evidence.Chunks = len(job.Progress.Snapshot())
	if err := engine.Run(ctx, job); err != nil {
		return fmt.Errorf("正式引擎下载：%w", err)
	}
	file, err := os.Open(filepath.Join(directory, publicFile))
	if err != nil {
		return err
	}
	defer file.Close()
	digest := sha256.New()
	evidence.ActualSize, err = io.Copy(digest, file)
	if err != nil {
		return err
	}
	evidence.ActualSHA256 = hex.EncodeToString(digest.Sum(nil))
	if evidence.ActualSize != evidence.ExpectedSize || evidence.ActualSHA256 != evidence.ExpectedSHA256 {
		return errors.New("公开样本最终大小或 SHA-256 不匹配")
	}
	evidence.Passed = true
	return nil
}

// main 仅在显式运行该验证程序时联网；错误文本统一脱敏，证据不含签名地址或访问凭据。
func main() {
	output := flag.String("output", "artifacts/download-v1/02-huggingface/public-download.json", "验证结果 JSON 路径")
	managed := flag.Bool("managed", false, "通过正式任务管理器验证 HF 来源，不使用真实 profile")
	flag.Parse()
	started := time.Now()
	evidence := publicEvidence{At: started.UTC(), Repository: publicRepo, Filename: publicFile}
	ctx, cancel := context.WithTimeout(context.Background(), 90*time.Second)
	defer cancel()
	var err error
	if *managed {
		err = runManagedPublic(ctx, &evidence)
	} else {
		err = runPublic(ctx, &evidence)
	}
	if err != nil {
		evidence.Error = diagnostics.Redact(err.Error())
	}
	evidence.Elapsed = time.Since(started).String()
	data, marshalErr := json.MarshalIndent(evidence, "", "  ")
	if marshalErr != nil {
		panic(marshalErr)
	}
	if err := os.MkdirAll(filepath.Dir(*output), 0700); err != nil {
		panic(err)
	}
	if err := os.WriteFile(*output, data, 0600); err != nil {
		panic(err)
	}
	fmt.Println(strings.TrimSpace(string(data)))
	if !evidence.Passed {
		os.Exit(1)
	}
}
