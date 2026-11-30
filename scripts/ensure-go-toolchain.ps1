# 将经过 Go 校验数据库验证的固定工具链放入项目，不修改系统安装或全局环境。
$ErrorActionPreference = 'Stop'
$toolchainProjectRoot = Split-Path $PSScriptRoot -Parent
$toolchainDirectory = Join-Path $toolchainProjectRoot '.tools/go1.26.11'
$readyMarker = Join-Path $toolchainDirectory '.opentdm-ready'
if (-not (Test-Path $readyMarker)) {
    # Go 不允许在模块缓存内使用 overlay，因此先复制经过校验的完整工具链。
    $env:GOTOOLCHAIN = 'go1.26.11'
    $env:GOSUMDB = 'sum.golang.org'
    go version | Out-Null
    if ($LASTEXITCODE -ne 0) { throw '下载或验证 Go 1.26.11 失败' }
    $verifiedSource = go env GOROOT
    New-Item -ItemType Directory -Force $toolchainDirectory | Out-Null
    robocopy $verifiedSource $toolchainDirectory /E /MT:8 /R:1 /W:1 /NFL /NDL /NJH /NJS /NP | Out-Null
    if ($LASTEXITCODE -ge 8) { throw '复制项目专属工具链失败' }
    # 完成标记只在复制成功后生成，中断的复制不能被当作可用工具链。
    Set-Content $readyMarker 'go1.26.11 windows/amd64' -Encoding ascii
}
$env:GOROOT = $toolchainDirectory
$env:GOTOOLCHAIN = 'local'
$env:PATH = (Join-Path $toolchainDirectory 'bin') + [IO.Path]::PathSeparator + $env:PATH
