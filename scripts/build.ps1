param([switch]$WithoutMemoryFix)

# 发布构建使用锁定依赖、嵌入前端和 DPI 清单，不启动开发服务器。
. (Join-Path $PSScriptRoot 'env.ps1')
. (Join-Path $PSScriptRoot 'ensure-go-toolchain.ps1')
Push-Location $ProjectRoot
try {
    New-Item -ItemType Directory -Force build/bin | Out-Null
    go run github.com/akavel/rsrc@v0.10.2 -manifest build/windows/app.manifest -o app_windows_amd64.syso -arch amd64
    if ($LASTEXITCODE -ne 0) { throw 'Windows 清单生成失败' }
    # Go 1.26 的静态熵缓冲在 Windows 多提交 32 MiB；默认采用已验证的按需分配补丁。
    $buildArguments = @('build', '-trimpath', '-tags', 'production', '-ldflags', '-s -w -H windowsgui', '-o', 'build/bin/OpenTDM.exe')
    if (-not $WithoutMemoryFix) {
        $overlayFile = & (Join-Path $PSScriptRoot 'prepare-go-overlay.ps1') -CompilerRoot $env:GOROOT
        $buildArguments += @('-overlay', $overlayFile)
    }
    go @buildArguments .
    if ($LASTEXITCODE -ne 0) { throw '发布构建失败' }
    $binaryHash = (Get-FileHash build/bin/OpenTDM.exe -Algorithm SHA256).Hash
    # 记录二进制与补丁来源，避免将未修补对照程序误当成已经通过的发布程序。
    [ordered]@{
        BinarySHA256 = $binaryHash; GoVersion = (go version); WailsVersion = 'v3.1.0'
        MemoryFix = (-not $WithoutMemoryFix); DefaultSoftwareRendering = $true; DefaultSharedSoftwareRenderer = $true
        DefaultBrowserSubresourceFilter = $false
        OverlaySHA256 = if ($WithoutMemoryFix) { $null } else { (Get-FileHash build/go-overlay/entropy_fips140.go.txt -Algorithm SHA256).Hash }
    } | ConvertTo-Json -Depth 4 | Set-Content build/bin/build-info.json -Encoding utf8
    Write-Output $binaryHash
} finally {
    Pop-Location
}
