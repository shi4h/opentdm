param(
    [Parameter(Mandatory=$true)][int]$AppProcessId,
    [Parameter(Mandatory=$true)][ValidateSet(100,125,150)][int]$Scale,
    [Parameter(Mandatory=$true)][string]$EvidenceDirectory
)

# 只操作已确认的本轮主窗口及详情；原生 DPI 与实际尺寸随截图保存，不以截图像素反推缩放。
$ErrorActionPreference='Stop'
Add-Type -AssemblyName UIAutomationClient
Add-Type -TypeDefinition 'using System; using System.Runtime.InteropServices; public static class NativeDpi { [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr hWnd); }'
New-Item -ItemType Directory -Force $EvidenceDirectory | Out-Null
$condition=[System.Windows.Automation.PropertyCondition]::new([System.Windows.Automation.AutomationElement]::ProcessIdProperty,$AppProcessId)
$windows=@([System.Windows.Automation.AutomationElement]::RootElement.FindAll([System.Windows.Automation.TreeScope]::Children,$condition))
$main=$windows | Where-Object {$_.Current.Name -eq 'OpenTDM'}
$details=$windows | Where-Object {$_.Current.Name -eq '下载详情 — OpenTDM'}
if (-not $main -or -not $details -or $windows.Count -ne 2) { throw '本轮必须只有主窗口和唯一详情' }
foreach ($window in $windows) {
    if ([NativeDpi]::GetDpiForWindow([intptr]$window.Current.NativeWindowHandle) -ne 96*$Scale/100) { throw '原生窗口 DPI 与目标档位不符' }
}

# Save-View 从实际窗口获取可访问树和截图，失败不生成替代图片，尺寸另存供复查。
function Save-View([object]$Window,[string]$Name) {
    $handle=$Window.Current.NativeWindowHandle
    $jsonPath=Join-Path $EvidenceDirectory "$Name.json"
    orca computer get-app-state --app "pid:$AppProcessId" --window-id $handle --json > $jsonPath
    $state=Get-Content -LiteralPath $jsonPath -Raw | ConvertFrom-Json
    if (-not $state.ok -or -not $state.result.screenshot.path) { throw "截图失败：$Name" }
    Copy-Item -LiteralPath $state.result.screenshot.path -Destination (Join-Path $EvidenceDirectory "$Name.png")
    [ordered]@{Dpi=[NativeDpi]::GetDpiForWindow([intptr]$handle); Bounds=$Window.Current.BoundingRectangle.ToString(); Handle=$handle} | ConvertTo-Json | Set-Content (Join-Path $EvidenceDirectory "$Name-geometry.json") -Encoding utf8
}

# 默认与最小逻辑尺寸使用同一缩放换算，覆盖窄窗口下工具栏、状态栏和详情底部操作。
$factor=$Scale/100
$main.GetCurrentPattern([System.Windows.Automation.TransformPattern]::Pattern).Resize(1040*$factor,660*$factor)
$details.GetCurrentPattern([System.Windows.Automation.TransformPattern]::Pattern).Resize(720*$factor,560*$factor)
Save-View $main 'main-default'
Save-View $details 'details-default'
$main.GetCurrentPattern([System.Windows.Automation.TransformPattern]::Pattern).Resize(720*$factor,460*$factor)
$details.GetCurrentPattern([System.Windows.Automation.TransformPattern]::Pattern).Resize(520*$factor,420*$factor)
Save-View $main 'main-minimum'
Save-View $details 'details-minimum'

# 通过已验证的正式新增按钮检查表单，拍摄后取消；不提交额外下载或改变本轮单任务条件。
$button=$main.FindFirst([System.Windows.Automation.TreeScope]::Descendants,[System.Windows.Automation.PropertyCondition]::new([System.Windows.Automation.AutomationElement]::NameProperty,'新增下载'))
$button.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke()
try { Save-View $main 'form-minimum' } finally {
    $cancel=$main.FindFirst([System.Windows.Automation.TreeScope]::Descendants,[System.Windows.Automation.PropertyCondition]::new([System.Windows.Automation.AutomationElement]::NameProperty,'取消'))
    if (-not $cancel) { throw '新增表单未正常打开' }
    $cancel.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke()
}
Get-CimInstance Win32_Process -Filter "Name='msedgewebview2.exe'" | Where-Object {$_.CommandLine -like '*ticket-07-live*' -and $_.CommandLine -like '*--type=renderer*'} | Select-Object ProcessId,CommandLine | ConvertTo-Json | Set-Content (Join-Path $EvidenceDirectory 'renderers.json') -Encoding utf8
