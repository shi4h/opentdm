// Package tasks 管理 OpenTDM 独立任务的提交、调度和落盘；不读取旧 TDM 配置。
package tasks

import (
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"regexp"
	"strconv"
	"strings"
	"time"
	"unicode/utf16"

	"opentdm/internal/diagnostics"
	"opentdm/internal/huggingface"
	"opentdm/internal/transfer"
)

type AddRequest struct {
	Connections *int   `json:"connections,omitempty"`
	Submission  string `json:"submission"`
	URL         string `json:"url"`
	Directory   string `json:"directory"`
	Filename    string `json:"filename"`
}
type AddResult struct {
	ID    string `json:"id"`
	Field string `json:"field"`
	Error string `json:"error"`
}

type ActionResult struct {
	Error  string `json:"error"`
	Notice string `json:"notice"`
}
type Record struct {
	Removing          bool                  `json:"removing,omitempty"`
	Connections       int                   `json:"connections,omitempty"`
	HuggingFace       *huggingface.Identity `json:"huggingFace,omitempty"`
	ID                string                `json:"id"`
	Submission        string                `json:"submission"`
	Fingerprint       string                `json:"fingerprint"`
	URL               string                `json:"url"`
	Directory         string                `json:"directory"`
	Meta              transfer.Metadata     `json:"meta"`
	State             string                `json:"state"`
	Error             string                `json:"error"`
	ErrorAt           time.Time             `json:"errorAt"`
	ErrorStage        string                `json:"errorStage,omitempty"`
	ErrorChunk        int                   `json:"errorChunk,omitempty"`
	ErrorAttempts     int                   `json:"errorAttempts,omitempty"`
	ErrorAttemptLimit int                   `json:"errorAttemptLimit,omitempty"`
	Chunks            []transfer.Chunk      `json:"chunks"`
}
type TaskView struct {
	Removing           bool                 `json:"removing"`
	Connections        int                  `json:"connections"`
	RunningConnections int                  `json:"runningConnections"`
	ActiveTransfers    int                  `json:"activeTransfers"`
	WaitingResources   int                  `json:"waitingResources"`
	ID                 string               `json:"id"`
	Filename           string               `json:"filename"`
	Directory          string               `json:"directory"`
	State              string               `json:"state"`
	Size               int64                `json:"size"`
	Downloaded         int64                `json:"downloaded"`
	Speed              int64                `json:"speed"`
	Remaining          int64                `json:"remaining"`
	Ranges             bool                 `json:"ranges"`
	Error              string               `json:"error"`
	ErrorAt            time.Time            `json:"errorAt"`
	ErrorStage         string               `json:"errorStage"`
	ErrorChunk         int                  `json:"errorChunk"`
	ErrorAttempts      int                  `json:"errorAttempts"`
	ErrorAttemptLimit  int                  `json:"errorAttemptLimit"`
	Retry              transfer.RetryStatus `json:"retry"`
	Operation          string               `json:"operation"`
	Notice             string               `json:"notice"`
	Restart            bool                 `json:"restart"`
}
type Snapshot struct {
	Tasks            []TaskView `json:"tasks"`
	DefaultDirectory string     `json:"defaultDirectory"`
	StorageError     string     `json:"storageError"`
	Closing          bool       `json:"closing"`
}

var safeID = regexp.MustCompile(`^[a-f0-9]{32}$`)

// publicError 隐藏网络诊断中的完整链接，保留阶段、状态码和文件系统错误供用户处理。
func publicError(err error) string {
	return diagnostics.Redact(err.Error())
}

// validFilename 按 Windows 文件规则拒绝路径、设备名及尾部空白，防止服务端文件名越出用户目录。
func validFilename(filename string) error {
	if filename == "" || strings.TrimSpace(filename) != filename || strings.HasSuffix(filename, ".") || len(utf16.Encode([]rune(filename))) > 180 {
		return errors.New("文件名不能为空、过长或以空格和句点结尾")
	}
	if strings.ContainsAny(filename, `<>:"/\|?*`) || strings.IndexFunc(filename, func(r rune) bool { return r < 32 }) >= 0 {
		return errors.New("文件名不能包含路径分隔符或 Windows 保留字符")
	}
	// Windows 设备名即使带扩展名也不能用作普通下载文件；超脚本数字也属于设备别名。
	stem := strings.ToUpper(strings.TrimSpace(strings.SplitN(filename, ".", 2)[0]))
	if stem == "CON" || stem == "PRN" || stem == "AUX" || stem == "NUL" || stem == "CONIN$" || stem == "CONOUT$" ||
		(strings.HasPrefix(stem, "COM") || strings.HasPrefix(stem, "LPT")) && len([]rune(stem)) == 4 && strings.ContainsRune("123456789¹²³", []rune(stem)[3]) {
		return errors.New("该文件名是 Windows 保留名称，请修改")
	}
	return nil
}

// writableDirectory 校验现有绝对目录并执行独占试写；失败不会创建任务或丢弃表单输入。
func writableDirectory(directory string) (string, error) {
	if !filepath.IsAbs(directory) {
		return "", errors.New("请选择完整的保存目录路径")
	}
	canonical, err := filepath.EvalSymlinks(filepath.Clean(directory))
	if err != nil {
		return "", fmt.Errorf("保存目录不可用：%w", err)
	}
	info, err := os.Stat(canonical)
	if err != nil {
		return "", err
	}
	if !info.IsDir() {
		return "", errors.New("保存位置必须是目录")
	}
	// 检查实际写权限而不靠文件属性猜测；清理范围只有本次创建的探针文件。
	probe, err := os.CreateTemp(canonical, ".opentdm-write-*")
	if err != nil {
		return "", fmt.Errorf("保存目录不可写：%w", err)
	}
	err = errors.Join(probe.Close(), os.Remove(probe.Name()))
	if err != nil {
		return "", fmt.Errorf("保存目录写入校验失败：%w", err)
	}
	return canonical, nil
}

// fingerprint 绑定一次提交的全部内容，避免相同幂等键被不同表单误用。
func fingerprint(request AddRequest) string {
	value := request.URL + "\x00" + request.Directory + "\x00" + request.Filename
	// 默认八路保持旧提交键的指纹算法；显式其他配置不能复用同一次不同内容的提交。
	if request.Connections != nil && *request.Connections != transfer.DefaultConnections {
		value += "\x00connections=" + strconv.Itoa(*request.Connections)
	}
	sum := sha256.Sum256([]byte(value))
	return hex.EncodeToString(sum[:])
}

// targetKey 将 Windows 大小写不敏感的目标统一，用于阻止未完成任务争抢同一个文件。
func targetKey(directory, filename string) string {
	return strings.ToLower(filepath.Join(directory, filename))
}
