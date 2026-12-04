param(
    [Parameter(Mandatory = $true)][int]$AppProcessId,
    [ValidateRange(1, 7200)][int]$DurationSeconds = 240,
    [ValidateRange(0, 3600)][int]$WarmupSeconds = 60,
    [ValidateSet('idle', 'details', 'endurance')][string]$Scenario = 'idle',
    [ValidatePattern('^[A-Za-z0-9_-]+$')][string]$EvidenceGroup = 'ticket-01'
)

# 从指定主进程沿父子关系采样，并用专属用户数据路径识别可能重新挂接的 WebView2。
. (Join-Path $PSScriptRoot 'env.ps1')
$rootProcess = Get-Process -Id $AppProcessId -ErrorAction Stop
$expectedExe = $rootProcess.Path
# 候选构建可在隔离 profile 中测量，不要求覆盖现用 EXE；仍严格限定本项目 build/bin 下的命名构建。
if ((Split-Path $expectedExe -Parent) -ne (Join-Path $ProjectRoot 'build/bin') -or (Split-Path $expectedExe -Leaf) -notmatch '^OpenTDM(?:-[A-Za-z0-9-]+)?\.exe$') { throw '目标不是本项目的 OpenTDM 构建' }
if ($WarmupSeconds -ge $DurationSeconds) { throw '预热时间必须小于采样总时长' }
$rootStarted = $rootProcess.StartTime.ToUniversalTime()
$rootRecord = Get-CimInstance Win32_Process -Filter "ProcessId = $AppProcessId"
$profilePath = Join-Path $ProjectRoot 'data/webview2'
# 验收配置拥有独立 WebView 目录；读取实际启动参数，防止把默认实例的子进程混入。
if ($rootRecord.CommandLine -match '-test-profile\s+"?([A-Za-z0-9_-]+)"?') {
    $profilePath = Join-Path $ProjectRoot "artifacts/$($Matches[1])/app-data/webview2"
} else {
    # QA 可由启动配置指定 profile，命令行不含参数时必须读取其真实浏览器子进程，不能误归入普通数据目录。
    $browserRecord = Get-CimInstance Win32_Process -Filter "ParentProcessId = $AppProcessId" | Where-Object Name -eq 'msedgewebview2.exe' | Select-Object -First 1
    if ($browserRecord -and $browserRecord.CommandLine -match '--user-data-dir="([^"]+)"') {
        $browserDataPath = [IO.Path]::GetFullPath($Matches[1])
        $candidateProfile = if ((Split-Path $browserDataPath -Leaf) -eq 'EBWebView') { Split-Path $browserDataPath -Parent } else { $browserDataPath }
        if (-not $candidateProfile.StartsWith($ProjectRoot + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase)) { throw '浏览器 profile 不属于本项目' }
        $profilePath = $candidateProfile
    }
}
$stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
$outputDir = Join-Path $ProjectRoot "artifacts/$EvidenceGroup/$stamp-$Scenario"
New-Item -ItemType Directory -Force $outputDir | Out-Null

# 保存环境、构建哈希和采样参数，后续可以对照原始 CSV 重算而非只信任汇总。
$osInfo = Get-CimInstance Win32_OperatingSystem
$binaryBuildInfo = @(go version -m $expectedExe)
$binaryGo = [regex]::Match($binaryBuildInfo[0], 'go\d+\.\d+(?:\.\d+)?').Value
$metadata = [ordered]@{
    Scenario = $Scenario; RootProcessId = $AppProcessId; RootStartedUtc = $rootStarted.ToString('o')
    DurationSeconds = $DurationSeconds; WarmupSeconds = $WarmupSeconds
    OS = $osInfo.Caption; OSVersion = $osInfo.Version; Build = $osInfo.BuildNumber
    Executable = $expectedExe; SHA256 = (Get-FileHash $expectedExe -Algorithm SHA256).Hash
    Go = $binaryGo; BuildInfo = $binaryBuildInfo; Wails = 'v3.1.0'; WebViewProfile = $profilePath
    LaunchCommand = $rootRecord.CommandLine; MainWindowTitle = $rootProcess.MainWindowTitle
    WebView2Version = (Get-ItemProperty 'HKLM:/SOFTWARE/WOW6432Node/Microsoft/EdgeUpdate/Clients/*' | Where-Object name -eq 'Microsoft Edge WebView2 Runtime').pv
    ScaleEvidence = '缩放系数见 processes.csv 的渲染器 --device-scale-factor；视觉验收须单独记录'
    Metric = '汇总 PrivateMemorySize64；工作集仅作辅助，简单相加可能重复计算共享页'
}
$metadata | ConvertTo-Json -Depth 5 | Set-Content (Join-Path $outputDir 'environment.json') -Encoding utf8
$samples = [System.Collections.Generic.List[object]]::new()
$known = @{}
$previousCpu = @{}
$timer = [System.Diagnostics.Stopwatch]::StartNew()
$sampleFile = Join-Path $outputDir 'samples.csv'
$processFile = Join-Path $outputDir 'processes.csv'

# 每个 PID 同时记录创建时间，防止 Windows 重用已退出的 PID 后误统计其他应用。
for ($index = 0; $index -lt $DurationSeconds; $index++) {
    $allProcesses = @(Get-CimInstance Win32_Process)
    $root = $allProcesses | Where-Object { $_.ProcessId -eq $AppProcessId }
    if (-not $root -or $root.CreationDate.ToUniversalTime().Subtract($rootStarted).Duration().TotalSeconds -gt 1) {
        throw "应用退出或 PID 被重用，采样不完整：$outputDir"
    }
    $members = @{}
    $members[$AppProcessId] = $root
    # 复查已识别成员，保留父进程先退出但自身仍存活的辅助进程。
    foreach ($process in $allProcesses) {
        $identity = '{0}:{1}' -f $process.ProcessId, $process.CreationDate.ToUniversalTime().Ticks
        $profileMatch = $process.Name -eq 'msedgewebview2.exe' -and $process.CommandLine -and $process.CommandLine.Contains($profilePath)
        if ($known.ContainsKey($identity) -or $profileMatch) { $members[[int]$process.ProcessId] = $process }
    }
    # 逐层扩展子进程，包含新建渲染器及 GPU、网络等辅助进程，不依赖固定 PID 列表。
    do {
        $before = $members.Count
        foreach ($process in $allProcesses) {
            $parent = $members[[int]$process.ParentProcessId]
            if ($parent -and $process.CreationDate -ge $parent.CreationDate) { $members[[int]$process.ProcessId] = $process }
        }
    } while ($members.Count -gt $before)
    $privateBytes = 0L
    $workingBytes = 0L
    $cpuDelta = 0.0
    $count = 0
    $elapsed = $timer.Elapsed.TotalSeconds
    $timestamp = [DateTime]::UtcNow.ToString('o')
    foreach ($process in $members.Values) {
        $identity = '{0}:{1}' -f $process.ProcessId, $process.CreationDate.ToUniversalTime().Ticks
        $known[$identity] = $true
        $live = Get-Process -Id $process.ProcessId -ErrorAction SilentlyContinue
        if (-not $live) { continue }
        # 在 CIM 枚举与实际读计数器之间可能退出，再次核对身份并保留每个进程的完整读数。
        try {
            if ($live.StartTime.ToUniversalTime().Subtract($process.CreationDate.ToUniversalTime()).Duration().TotalSeconds -gt 1) { continue }
            $private = $live.PrivateMemorySize64
            $working = $live.WorkingSet64
            $cpu = $live.TotalProcessorTime.TotalSeconds
        } catch { continue }
        # 整数 0 会选中 Math.Max 的整数重载，将短采样 CPU 小数舍入为零；明确采用 double 保留真实增量。
        if ($previousCpu.ContainsKey($identity)) { $cpuDelta += [Math]::Max([double]0, [double]($cpu - $previousCpu[$identity])) }
        $previousCpu[$identity] = $cpu
        $privateBytes += $private
        $workingBytes += $working
        $count++
        # 进程命令行用于复查归属；应用只接受测试配置等启动参数，下载链接不放在命令行。
        [pscustomobject]@{
            Sample = $index; TimestampUtc = $timestamp; PID = $process.ProcessId; PPID = $process.ParentProcessId
            CreatedUtc = $process.CreationDate.ToUniversalTime().ToString('o'); Name = $process.Name
            PrivateBytes = $private; WorkingSetBytes = $working; CpuSeconds = $cpu; CommandLine = $process.CommandLine
        } | Export-Csv $processFile -Append -Encoding utf8
    }
    $phase = if ($elapsed -lt $WarmupSeconds) { 'warmup' } else { 'stable' }
    $row = [pscustomobject]@{
        Sample = $index; TimestampUtc = $timestamp; ElapsedSeconds = [Math]::Round($elapsed, 3); Phase = $phase
        Scenario = $Scenario; ProcessCount = $count; PrivateMiB = $privateBytes / 1MB
        WorkingSetMiB = $workingBytes / 1MB; CpuSecondsDelta = $cpuDelta
    }
    $samples.Add($row)
    $row | Export-Csv $sampleFile -Append -Encoding utf8
    # 按单调时钟补齐下一秒；采样延迟不会悄悄变成更高频率的读数。
    $remaining = (($index + 1) * 1000) - $timer.Elapsed.TotalMilliseconds
    if ($remaining -gt 0) { Start-Sleep -Milliseconds ([int]$remaining) }
}

# 骨架只对 idle 的 150 MiB 做硬判断；详情增量不得冒充活动下载预算通过。
$stable = @($samples | Where-Object Phase -eq 'stable')
$sorted = @($stable.PrivateMiB | Sort-Object)
$median = if ($sorted.Count % 2) { $sorted[[int][Math]::Floor($sorted.Count / 2)] } else { ($sorted[$sorted.Count / 2 - 1] + $sorted[$sorted.Count / 2]) / 2 }
$summary = [ordered]@{
    Scenario = $Scenario; TotalSamples = $samples.Count; StableSamples = $stable.Count
    StableMedianMiB = $median; StablePeakMiB = ($stable.PrivateMiB | Measure-Object -Maximum).Maximum
    WarmupPeakMiB = ($samples | Where-Object Phase -eq 'warmup' | Measure-Object PrivateMiB -Maximum).Maximum
    IdleBudgetMiB = 150; IdlePass = ($Scenario -eq 'idle' -and ($sorted[-1] -le 150) -and $stable.Count -ge 180)
    OutputDirectory = $outputDir
}
$summary | ConvertTo-Json -Depth 5 | Set-Content (Join-Path $outputDir 'summary.json') -Encoding utf8
$summary | ConvertTo-Json -Depth 5
