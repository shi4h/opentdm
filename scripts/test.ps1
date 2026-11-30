param([switch]$Race)

# 所有测试使用项目工具链和发布 overlay；临时下载文件归属项目内的测试缓存。
. (Join-Path $PSScriptRoot 'env.ps1')
$overlayFile = & (Join-Path $PSScriptRoot 'prepare-go-overlay.ps1') -CompilerRoot $env:GOROOT
$testArguments = @('test', '-overlay', $overlayFile, '-count=1', '-timeout=90s', '-v')
if ($Race) {
    # Windows race 运行时需要 C 编译器；仅影响本进程 PATH，不修改用户全局安装。
    $compilerDirectory = Join-Path $ProjectRoot '.tools/w64devkit-2.11.0/w64devkit/bin'
    $compiler = Join-Path $compilerDirectory 'gcc.exe'
    if (-not (Test-Path -LiteralPath $compiler)) { throw '缺少项目内 w64devkit 2.11.0，安装来源与校验值见任务 02 报告' }
    $env:PATH = $compilerDirectory + [IO.Path]::PathSeparator + $env:PATH
    $env:CC = $compiler
    $env:CGO_ENABLED = '1'
    $testArguments += '-race'
}
Push-Location $ProjectRoot
try {
    go @testArguments ./...
    if ($LASTEXITCODE -ne 0) { throw '测试失败，请检查输出' }
    go vet -overlay $overlayFile ./...
    if ($LASTEXITCODE -ne 0) { throw '静态检查失败，请检查输出' }
} finally { Pop-Location }
