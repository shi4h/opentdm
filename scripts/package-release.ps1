param(
    [ValidatePattern('^\d+\.\d+\.\d+$')][string]$Version='1.0.0',
    [string]$BinaryPath='build/bin/OpenTDM.exe',
    [string]$OutputDirectory='dist'
)

# 发布包保留运行定位需要的文档目录，只复制明确列出的公开文件，不携带数据、凭据或测试 profile。
$ErrorActionPreference='Stop'
$ReleaseRoot=Split-Path $PSScriptRoot -Parent
$ReleaseOutput=[IO.Path]::GetFullPath((Join-Path $ReleaseRoot $OutputDirectory))
if(-not $ReleaseOutput.StartsWith($ReleaseRoot+[IO.Path]::DirectorySeparatorChar,[StringComparison]::OrdinalIgnoreCase)){throw '发布输出必须位于项目目录内'}
$ReleaseName="OpenTDM-v$Version-windows-amd64"
$ReleaseStage=Join-Path $ReleaseOutput $ReleaseName
$ReleaseArchive=Join-Path $ReleaseOutput ($ReleaseName+'.zip')
if((Test-Path -LiteralPath $ReleaseStage) -or (Test-Path -LiteralPath $ReleaseArchive)){throw '发布目录或压缩包已经存在，请保留已有产物并指定新输出目录'}
$ReleaseBinary=[IO.Path]::GetFullPath((Join-Path $ReleaseRoot $BinaryPath))
if(-not (Test-Path -LiteralPath $ReleaseBinary -PathType Leaf)){throw '发布 EXE 不存在'}
New-Item -ItemType Directory -Force $ReleaseStage | Out-Null

# EXE 放在包根即可由现有 projectRoot 找到 docs/specs/desktop-v0.md，完整解压后无需源码或开发工具。
Copy-Item -LiteralPath $ReleaseBinary -Destination (Join-Path $ReleaseStage 'OpenTDM.exe')
foreach($name in @('README.md','LICENSE','THIRD-PARTY-NOTICES.md','GLOSSARY.md','VERSION')) {
    Copy-Item -LiteralPath (Join-Path $ReleaseRoot $name) -Destination (Join-Path $ReleaseStage $name)
}
Copy-Item -LiteralPath (Join-Path $ReleaseRoot 'docs') -Destination (Join-Path $ReleaseStage 'docs') -Recurse
Copy-Item -LiteralPath (Join-Path $ReleaseRoot "docs/releases/v$Version.md") -Destination (Join-Path $ReleaseStage '使用说明.md')
$ReleaseInfo=Get-Content (Join-Path $ReleaseRoot 'build/bin/build-info.json') -Raw | ConvertFrom-Json
$ReleaseHash=(Get-FileHash -LiteralPath $ReleaseBinary -Algorithm SHA256).Hash
if($ReleaseInfo.BinarySHA256 -ne $ReleaseHash){throw '构建信息与发布 EXE 摘要不符'}
$ReleaseInfo | Add-Member -Force -NotePropertyName Version -NotePropertyValue $Version
$ReleaseInfo | Add-Member -Force -NotePropertyName ReleaseTag -NotePropertyValue "v$Version"
$ReleaseInfo | Add-Member -Force -NotePropertyName SourceCommit -NotePropertyValue ((git -C $ReleaseRoot rev-parse HEAD).Trim())
$ReleaseInfo | ConvertTo-Json -Depth 6 | Set-Content (Join-Path $ReleaseStage 'build-info.json') -Encoding utf8

# 核对的是分发边界和字节完整性，不启动软件或长时间测试；程序会在用户首次运行时创建自己的 data。
Compress-Archive -LiteralPath $ReleaseStage -DestinationPath $ReleaseArchive -CompressionLevel Optimal
$ArchiveHash=(Get-FileHash -LiteralPath $ReleaseArchive -Algorithm SHA256).Hash.ToLowerInvariant()
[IO.File]::WriteAllText((Join-Path $ReleaseOutput 'SHA256SUMS.txt'),"$ArchiveHash  $ReleaseName.zip`n",[Text.UTF8Encoding]::new($false))
[ordered]@{version=$Version;archive=$ReleaseArchive;archiveSHA256=$ArchiveHash;binarySHA256=$ReleaseHash;sourceCommit=$ReleaseInfo.SourceCommit} | ConvertTo-Json -Depth 4
