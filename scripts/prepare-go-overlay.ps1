param([Parameter(Mandatory = $true)][string]$CompilerRoot)

# 只接受已核查的 Go 1.26.11 源码；工具链升级后必须重新审查，禁止盲目套用密码库补丁。
$ErrorActionPreference = 'Stop'
$overlayProjectRoot = Split-Path $PSScriptRoot -Parent
$originalFile = Join-Path $CompilerRoot 'src/crypto/internal/fips140/drbg/entropy_fips140.go'
$originalHash = (Get-FileHash $originalFile -Algorithm SHA256).Hash
if ($originalHash -ne 'BD3C834A29E31C93E56D81DA54D4A874561814A86550DE1456C8D6D40A9C5FDA') {
    throw 'Go 熵源文件与已核查版本不一致，请重新审查内存补丁'
}

# 生成替代文件与 overlay 映射，原工具链文件保持原样，构建可随时撤销补丁。
$overlayDir = Join-Path $overlayProjectRoot '.cache/go-overlay'
New-Item -ItemType Directory -Force $overlayDir | Out-Null
$patchedFile = Join-Path $overlayDir 'entropy_fips140.go'
Copy-Item (Join-Path $overlayProjectRoot 'build/go-overlay/entropy_fips140.go.txt') $patchedFile -Force
$overlayFile = Join-Path $overlayDir 'overlay.json'
@{ Replace = @{ $originalFile = $patchedFile } } | ConvertTo-Json -Depth 4 | Set-Content $overlayFile -Encoding utf8
Write-Output $overlayFile
