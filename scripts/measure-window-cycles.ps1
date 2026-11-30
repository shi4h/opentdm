param(
    [Parameter(Mandatory=$true)][int]$AppProcessId,
    [Parameter(Mandatory=$true)][long]$MainWindowHandle,
    [Parameter(Mandatory=$true)][string]$EvidenceDirectory,
    [string]$MemorySamples,
    [hashtable]$Schedule=@{Cycles=30; HalfSeconds=30}
)

# 操作已经验证过的正式按钮与原生关闭接口；不调用内部测试服务，不替换发布程序。
$ErrorActionPreference = 'Stop'
# 调度参数作为一个对象传入，避免脚本调用堆叠过多参数；正式运行使用默认三十分钟口径。
$Cycles=[int]$Schedule.Cycles
$HalfSeconds=[int]$Schedule.HalfSeconds
if ($Cycles -lt 1 -or $Cycles -gt 30 -or $HalfSeconds -lt 2 -or $HalfSeconds -gt 30) { throw '循环数或半周期超出验收工具支持范围' }
Add-Type -AssemblyName UIAutomationClient
$evidencePath = [IO.Path]::GetFullPath($EvidenceDirectory)
New-Item -ItemType Directory -Force $evidencePath | Out-Null
$eventsPath = Join-Path $evidencePath 'window-events.jsonl'
if (Test-Path -LiteralPath $eventsPath) { throw '窗口证据已存在，请指定新目录' }
$condition = [System.Windows.Automation.PropertyCondition]::new([System.Windows.Automation.AutomationElement]::ProcessIdProperty,$AppProcessId)
$main = [System.Windows.Automation.AutomationElement]::FromHandle([intptr]$MainWindowHandle)
if ($main.Current.ProcessId -ne $AppProcessId -or $main.Current.Name -ne 'OpenTDM') { throw '主窗口身份不符' }

# Get-TestWindows 只枚举本轮进程的顶层窗口，避免读取或关闭用户其他应用窗口。
function Get-TestWindows {
    return @([System.Windows.Automation.AutomationElement]::RootElement.FindAll([System.Windows.Automation.TreeScope]::Children,$condition))
}

# Wait-Deadline 使用单调时钟，固定每半分钟的边界；操作耗时不会累积成更长或更短的循环。
function Wait-Deadline([double]$Seconds) {
    while ($clock.Elapsed.TotalSeconds -lt $Seconds) {
        $remaining = [Math]::Min(250,($Seconds-$clock.Elapsed.TotalSeconds)*1000)
        if ($remaining -gt 0) { Start-Sleep -Milliseconds ([int][Math]::Ceiling($remaining)) }
    }
}

# Wait-WindowCount 等待真实窗口注册或销毁，超时即宣告验收失效，不能仅根据点击成功计数。
function Wait-WindowCount([int]$Expected) {
    $deadline = [DateTime]::UtcNow.AddSeconds(10)
    do {
        $windows = @(Get-TestWindows)
        if ($windows.Count -eq $Expected) { return $windows }
        Start-Sleep -Milliseconds 50
    } while ([DateTime]::UtcNow -lt $deadline)
    throw "窗口数量未达到 $Expected，实际为 $($windows.Count)"
}

# Write-WindowEvent 保存真实完成时间和窗口身份，后续按实际打开/关闭时刻对齐内存及源端记录。
function Write-WindowEvent([int]$Cycle,[string]$Phase,[object[]]$Windows,[double]$RequestedAt) {
    $mainState = $main.GetCurrentPattern([System.Windows.Automation.WindowPattern]::Pattern).Current.WindowVisualState
    if ($main.Current.IsOffscreen -or $mainState -eq [System.Windows.Automation.WindowVisualState]::Minimized) { throw '主窗口未保持可见' }
    $record = [ordered]@{ Utc=[DateTime]::UtcNow.ToString('o'); Elapsed=$clock.Elapsed.TotalSeconds; Cycle=$Cycle; Phase=$Phase; RequestedAt=$RequestedAt; WindowCount=$Windows.Count; MainVisible=$true; Handles=@($Windows | ForEach-Object { $_.Current.NativeWindowHandle }) }
    $record | ConvertTo-Json -Compress -Depth 4 | Add-Content -LiteralPath $eventsPath -Encoding utf8
    Write-Output ("循环 {0}/{1}：{2}，窗口 {3}" -f $Cycle,$Cycles,$Phase,$Windows.Count)
}

# 正式循环前关闭已有详情，等待采样器完成六十秒预热；不以固定启动延迟猜测采样起点。
foreach ($window in @(Get-TestWindows)) {
    if ($window.Current.Name -eq '下载详情 — OpenTDM') { $window.GetCurrentPattern([System.Windows.Automation.WindowPattern]::Pattern).Close() }
}
$null = Wait-WindowCount 1
if ($MemorySamples) {
    $deadline = [DateTime]::UtcNow.AddSeconds(100)
    do {
        $last = if (Test-Path -LiteralPath $MemorySamples) { Import-Csv -LiteralPath $MemorySamples | Select-Object -Last 1 }
        if ($last -and [double]$last.ElapsedSeconds -ge 60) { break }
        Start-Sleep -Milliseconds 200
    } while ([DateTime]::UtcNow -lt $deadline)
    if (-not $last -or [double]$last.ElapsedSeconds -lt 60) { throw '未能确认采样器进入稳定期' }
}
$clock = [System.Diagnostics.Stopwatch]::StartNew()
$started = [DateTime]::UtcNow
$passed = $false
try {
    for ($cycle=1; $cycle -le $Cycles; $cycle++) {
        $offset = ($cycle-1)*2*$HalfSeconds
        Wait-Deadline $offset
        $buttonCondition = [System.Windows.Automation.PropertyCondition]::new([System.Windows.Automation.AutomationElement]::NameProperty,'查看详情')
        $button = $main.FindFirst([System.Windows.Automation.TreeScope]::Descendants,$buttonCondition)
        if (-not $button -or -not $button.Current.IsEnabled) { throw '详情按钮不可用，任务选择或应用状态已改变' }
        # 通过正式 UI Automation Invoke 触发按钮，与已手工检查的用户入口一致。
        $requested = $clock.Elapsed.TotalSeconds
        $button.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke()
        $windows = @(Wait-WindowCount 2)
        Write-WindowEvent $cycle 'open' $windows $requested
        Wait-Deadline ($offset+$HalfSeconds)
        $details = @($windows | Where-Object { $_.Current.Name -eq '下载详情 — OpenTDM' })
        if ($details.Count -ne 1) { throw '详情窗口身份或唯一性不符' }
        $requested = $clock.Elapsed.TotalSeconds
        $details[0].GetCurrentPattern([System.Windows.Automation.WindowPattern]::Pattern).Close()
        $windows = @(Wait-WindowCount 1)
        Write-WindowEvent $cycle 'closed' $windows $requested
        Wait-Deadline ($offset+2*$HalfSeconds)
    }
    $passed = $true
} finally {
    # 即使中断也保留失败结论；只有完整执行三十次标准循环才能作为正式耐久证据。
    [ordered]@{ StartedUtc=$started.ToString('o'); EndedUtc=[DateTime]::UtcNow.ToString('o'); Elapsed=$clock.Elapsed.TotalSeconds; Cycles=$Cycles; HalfSeconds=$HalfSeconds; Passed=$passed; Formal=($Cycles -eq 30 -and $HalfSeconds -eq 30); AppProcessId=$AppProcessId; MainWindowHandle=$MainWindowHandle } | ConvertTo-Json | Set-Content (Join-Path $evidencePath 'window-summary.json') -Encoding utf8
}
