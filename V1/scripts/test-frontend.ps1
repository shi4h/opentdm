# 前端测试仅使用 Node 内置测试运行器；发布应用及构建仍无需 Node 或额外依赖包。
$ErrorActionPreference = 'Stop'
$projectDirectory = Split-Path $PSScriptRoot -Parent
Push-Location $projectDirectory
try {
    # 先检查全部嵌入脚本，再验证刷新生命周期与列表分类；自动纳入后续内置测试文件。
    foreach ($source in Get-ChildItem frontend -Filter '*.js') {
        node --check $source.FullName
        if ($LASTEXITCODE -ne 0) { throw "前端语法检查失败：$($source.Name)" }
    }
    $testFiles = @(Get-ChildItem tests -Filter '*.test.mjs' | ForEach-Object { $_.FullName })
    node --test @testFiles
    if ($LASTEXITCODE -ne 0) { throw '前端行为测试失败' }
} finally { Pop-Location }
