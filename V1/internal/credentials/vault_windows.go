// Package credentials 只管理本应用 profile 的 HF 凭据，不读取浏览器、SDK 或其他程序的 Token。
package credentials

import (
	"crypto/sha256"
	"errors"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"sync"
	"unsafe"

	"golang.org/x/sys/windows"
)

type Vault struct {
	mu        sync.Mutex
	directory string
	entropy   [32]byte
}

// New 将密文绑定当前用户及 profile 路径，独立验收目录不能读到正式 profile 的凭据。
func New(directory string) *Vault {
	abs, _ := filepath.Abs(directory)
	return &Vault{directory: directory, entropy: sha256.Sum256([]byte("OpenTDM/HuggingFace/v1:" + strings.ToLower(abs)))}
}

// validToken 拒绝空白、控制字符及异常长度，避免将输入变成请求头或把整段日志误存为凭据。
func validToken(token string) bool {
	if !strings.HasPrefix(token, "hf_") || len(token) < 8 || len(token) > 2048 {
		return false
	}
	for _, c := range token[3:] {
		if !(c >= 'a' && c <= 'z' || c >= 'A' && c <= 'Z' || c >= '0' && c <= '9' || c == '_') {
			return false
		}
	}
	return true
}

// protect 调用当前用户 DPAPI，禁用交互提示；返回值复制后清理系统分配的敏感缓冲。
func (v *Vault) protect(input []byte, encrypt bool) ([]byte, error) {
	if len(input) == 0 {
		return nil, errors.New("凭据内容无效")
	}
	in := windows.DataBlob{Size: uint32(len(input)), Data: &input[0]}
	entropy := windows.DataBlob{Size: uint32(len(v.entropy)), Data: &v.entropy[0]}
	var out windows.DataBlob
	var err error
	if encrypt {
		err = windows.CryptProtectData(&in, nil, &entropy, 0, nil, windows.CRYPTPROTECT_UI_FORBIDDEN, &out)
	} else {
		err = windows.CryptUnprotectData(&in, nil, &entropy, 0, nil, windows.CRYPTPROTECT_UI_FORBIDDEN, &out)
	}
	runtime.KeepAlive(input)
	if err != nil {
		return nil, errors.New("无法保护或读取 HF Token，请在当前 Windows 用户下重新设置")
	}
	defer windows.LocalFree(windows.Handle(unsafe.Pointer(out.Data)))
	buffer := unsafe.Slice(out.Data, int(out.Size))
	result := append([]byte(nil), buffer...)
	clear(buffer)
	return result, nil
}

// Read 只读取本 profile 的密文，缺失表示匿名访问；解密错误不回显文件内容或系统缓冲。
func (v *Vault) Read() (string, error) {
	v.mu.Lock()
	defer v.mu.Unlock()
	file, err := os.Open(filepath.Join(v.directory, "hf-token.bin"))
	if errors.Is(err, os.ErrNotExist) {
		return "", nil
	}
	if err != nil {
		return "", errors.New("HF Token 存储不可读，请重新设置")
	}
	defer file.Close()
	info, err := file.Stat()
	if err != nil || !info.Mode().IsRegular() || info.Size() > 16384 {
		return "", errors.New("HF Token 密文格式无效，请重新设置")
	}
	// 限制读取量后才调用 DPAPI，避免损坏的配置造成无界分配。
	cipher := make([]byte, info.Size())
	if _, err := file.ReadAt(cipher, 0); err != nil {
		return "", errors.New("HF Token 密文读取失败")
	}
	plain, err := v.protect(cipher, false)
	if err != nil {
		return "", err
	}
	defer clear(plain)
	token := string(plain)
	if !validToken(token) {
		return "", errors.New("HF Token 解密结果无效，请重新设置")
	}
	return token, nil
}

// Set 先加密并同步临时文件再原子替换；失败保留原凭据，不把 Token 放进普通任务库。
func (v *Vault) Set(token string) error {
	token = strings.TrimSpace(token)
	if !validToken(token) {
		return errors.New("请输入有效的 hf_ 开头的 Token，不能包含空格或换行")
	}
	v.mu.Lock()
	defer v.mu.Unlock()
	plain := []byte(token)
	defer clear(plain)
	cipher, err := v.protect(plain, true)
	if err != nil {
		return err
	}
	file, err := os.CreateTemp(v.directory, ".hf-token-*.tmp")
	if err != nil {
		return errors.New("无法保存 HF Token，请检查数据目录权限")
	}
	defer os.Remove(file.Name())
	defer file.Close()
	// 密文落盘成功后才替换当前文件，系统存储不参与下载数据的清理。
	if _, err = file.Write(cipher); err == nil {
		err = file.Sync()
	}
	if closeErr := file.Close(); err == nil {
		err = closeErr
	}
	if err != nil {
		return errors.New("HF Token 保存失败，原设置已保留")
	}
	from, err := windows.UTF16PtrFromString(file.Name())
	if err != nil {
		return err
	}
	to, err := windows.UTF16PtrFromString(filepath.Join(v.directory, "hf-token.bin"))
	if err != nil {
		return err
	}
	if err = windows.MoveFileEx(from, to, windows.MOVEFILE_REPLACE_EXISTING|windows.MOVEFILE_WRITE_THROUGH); err != nil {
		return errors.New("HF Token 替换失败，原设置已保留")
	}
	return nil
}

// Clear 仅清除本 profile 的凭据文件；后续来源请求匿名执行，不修改已下载文件或其他应用设置。
func (v *Vault) Clear() error {
	v.mu.Lock()
	defer v.mu.Unlock()
	err := os.Remove(filepath.Join(v.directory, "hf-token.bin"))
	if err != nil && !errors.Is(err, os.ErrNotExist) {
		return errors.New("无法清除 HF Token，请检查数据目录权限")
	}
	return nil
}
