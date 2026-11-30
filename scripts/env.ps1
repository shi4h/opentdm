# 将工具缓存与临时构建文件限制在项目中，避免污染旧 TDM 或用户全局配置。
$ErrorActionPreference = 'Stop'
$ProjectRoot = Split-Path $PSScriptRoot -Parent
$env:GOPATH = Join-Path $ProjectRoot '.cache/go'
$env:GOMODCACHE = Join-Path $ProjectRoot '.cache/go/pkg/mod'
$env:GOCACHE = Join-Path $ProjectRoot '.cache/go-build'
$env:GOTMPDIR = Join-Path $ProjectRoot '.cache/tmp'
$env:TEMP = $env:GOTMPDIR
$env:TMP = $env:GOTMPDIR
$env:GOBIN = Join-Path $ProjectRoot '.tools'
$env:GOTOOLCHAIN = 'auto'
# Go 工具链通过该目录覆盖项隔离自身计数文件；仅影响当前进程，不改全局遥测配置。
$env:TEST_TELEMETRY_DIR = Join-Path $ProjectRoot '.cache/go-telemetry'
New-Item -ItemType Directory -Force $env:GOPATH,$env:GOMODCACHE,$env:GOCACHE,$env:GOTMPDIR,$env:GOBIN,$env:TEST_TELEMETRY_DIR | Out-Null
Set-Content -LiteralPath (Join-Path $env:TEST_TELEMETRY_DIR 'mode') -Value 'off' -Encoding ascii

# 已完整准备的项目工具链优先使用；初次构建由 ensure-go-toolchain.ps1 完成校验与安装。
$projectCompilerRoot = Join-Path $ProjectRoot '.tools/go1.26.11'
if (Test-Path (Join-Path $projectCompilerRoot '.opentdm-ready')) {
    $env:GOROOT = $projectCompilerRoot
    $env:GOTOOLCHAIN = 'local'
    $env:PATH = (Join-Path $projectCompilerRoot 'bin') + [IO.Path]::PathSeparator + $env:PATH
}
