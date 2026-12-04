<#
.SYNOPSIS
在项目内安装或调用锁定的 Rust 工具链，不改变用户全局 Rust 配置。
.DESCRIPTION
setup 安装工具链；build/check/test/fmt 执行必要检查；run 默认使用隔离 data-v2。
Release 选择发布构建；DataDirectory 仅影响本次运行，必须使用独立的绝对路径。
#>
[CmdletBinding()]
param(
    [ValidateSet('setup', 'build', 'package', 'check', 'test', 'test-frontend', 'fmt', 'format', 'run', 'metadata')]
    [string]$Action = 'check',
    [switch]$Release,
    [string]$DataDirectory
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$projectRoot = Split-Path -Parent $PSScriptRoot
$toolRoot = Join-Path $projectRoot '.tools\rust-v2'
$cargoDirectory = Join-Path $toolRoot 'cargo'
$cargo = Join-Path $cargoDirectory 'bin\cargo.exe'
$rustup = Join-Path $cargoDirectory 'bin\rustup.exe'
$toolchainText = Get-Content -LiteralPath (Join-Path $projectRoot 'rust-toolchain.toml') -Raw
$channel = [regex]::Match($toolchainText, 'channel\s*=\s*"([^"]+)"').Groups[1].Value
if (-not $channel) { throw 'rust-toolchain.toml 缺少固定版本' }

function Invoke-CheckedNative {
    <# 执行单个原生命令并检查退出码，防止构建失败后继续运行旧 EXE。 #>
    param([string]$Executable, [string[]]$ArgumentList)
    & $Executable @ArgumentList
    if ($LASTEXITCODE -ne 0) { throw "命令失败（退出码 $LASTEXITCODE）：$Executable" }
}

function Install-ProjectRust {
    <# 安装最小 MSVC 工具链；下载校验失败即停止，所有缓存位于项目 .tools。 #>
    if (-not (Test-Path -LiteralPath $rustup)) {
        New-Item -ItemType Directory -Path $toolRoot -Force | Out-Null
        $installer = Join-Path $toolRoot 'rustup-init.exe'
        $url = 'https://static.rust-lang.org/rustup/dist/x86_64-pc-windows-msvc/rustup-init.exe'
        Invoke-WebRequest -Uri $url -OutFile $installer

        # 同源摘要确认传输完整性；不执行未经完整下载的工具链安装器。
        $response = Invoke-WebRequest -Uri "$url.sha256"
        $checksum = if ($response.Content -is [byte[]]) { [Text.Encoding]::UTF8.GetString($response.Content) } else { [string]$response.Content }
        $expected = ($checksum.Trim() -split '\s+')[0]
        if ($expected -notmatch '^[0-9a-fA-F]{64}$' -or (Get-FileHash -LiteralPath $installer -Algorithm SHA256).Hash -ne $expected) {
            throw 'rustup 安装器摘要校验失败'
        }
        Invoke-CheckedNative $installer @('-y', '--no-modify-path', '--profile', 'minimal', '--default-host', 'x86_64-pc-windows-msvc', '--default-toolchain', $channel)
    }

    # 已有项目工具链也核对所锁版本及格式／静态检查组件，重复 setup 可安全补齐。
    Invoke-CheckedNative $rustup @('toolchain', 'install', $channel, '--profile', 'minimal', '--component', 'rustfmt', '--component', 'clippy')
    Invoke-CheckedNative $rustup @('run', $channel, 'rustc', '--version')
    Invoke-CheckedNative $cargo @('--version')
}

$previousEnvironment = @{}
foreach ($name in @('CARGO_HOME', 'RUSTUP_HOME', 'PATH', 'OPENTDM_V2_DATA_DIR')) {
    $previousEnvironment[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
}
Push-Location -LiteralPath $projectRoot
try {
    # 仅修改当前脚本进程的工具环境；finally 恢复，支持直接从现有 PowerShell 调用。
    $env:CARGO_HOME = $cargoDirectory
    $env:RUSTUP_HOME = Join-Path $toolRoot 'rustup'
    $env:PATH = "$(Join-Path $cargoDirectory 'bin');$env:PATH"
    if ($Action -eq 'setup') {
        Install-ProjectRust
    } else {
        if (-not (Test-Path -LiteralPath $cargo)) { throw '请先执行 ./scripts/rust-v2.ps1 setup' }
        $profileArguments = if ($Release) { @('--release') } else { @() }
        switch ($Action) {
            'build' { Invoke-CheckedNative $cargo (@('build', '--workspace', '--locked') + $profileArguments) }
            'package' {
                # 固定 release 配置并重新构建，仅将版本化 V2 ZIP 放入专属输出目录。
                Invoke-CheckedNative $cargo @('build', '--release', '--package', 'opentdm-desktop', '--locked')
                Invoke-CheckedNative 'python' @('-X', 'utf8', (Join-Path $PSScriptRoot 'package-v2.py'))
            }
            'check' { Invoke-CheckedNative $cargo (@('clippy', '--workspace', '--all-targets', '--locked') + $profileArguments + @('--', '-D', 'warnings')) }
            'test' { Invoke-CheckedNative $cargo (@('test', '--workspace', '--locked') + $profileArguments) }
            'test-frontend' {
                # 前端测试显式枚举 V2 副本，避免通配符行为不同或误运行 V1 参照目录。
                $testFiles = @(Get-ChildItem -LiteralPath (Join-Path $projectRoot 'tests') -Filter '*.test.mjs' -File | ForEach-Object FullName)
                if ($testFiles.Count -eq 0) { throw '没有找到 V2 前端测试' }
                Invoke-CheckedNative 'node' (@('--test', '--test-reporter=spec') + $testFiles)
            }
            'fmt' { Invoke-CheckedNative $cargo @('fmt', '--all', '--', '--check') }
            'format' { Invoke-CheckedNative $cargo @('fmt', '--all') }
            'metadata' { Invoke-CheckedNative $cargo @('metadata', '--locked', '--format-version', '1') }
            'run' {
                # 启动入口始终显式提供开发隔离目录；直接运行发布 EXE 才采用程序旁默认值。
                $env:OPENTDM_V2_DATA_DIR = if ($DataDirectory) { $DataDirectory } else { Join-Path $projectRoot '.scratch\rust-v2\development\data-v2' }
                Invoke-CheckedNative $cargo (@('run', '--locked', '--package', 'opentdm-desktop') + $profileArguments)
            }
        }
    }
} finally {
    Pop-Location
    foreach ($name in $previousEnvironment.Keys) {
        [Environment]::SetEnvironmentVariable($name, $previousEnvironment[$name], 'Process')
    }
}
