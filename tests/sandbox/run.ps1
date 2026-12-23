<#
.SYNOPSIS
在 Windows Sandbox 里对真正的 lunaseek.exe 做端到端测试。

.DESCRIPTION
沙箱每次都是全新的系统，断网，用完即毁，不影响本机的 LunaSeek。
同一套用例跑两种身份：
  same-user    LunaSeek 由登录用户自己启动
  other-admin  LunaSeek 由另一个管理员账户启动，登录用户不变

-Baseline 指定一个旧版本，用来证明用例确实能抓到问题：-MustFail 里的用例在旧版本上必须失败。

.EXAMPLE
.\tests\sandbox\run.ps1
-Setup 指定一个安装包，额外检查安装、覆盖安装和卸载。

.EXAMPLE
.\tests\sandbox\run.ps1 -Baseline v1.0.2
#>
param(
    [string]$Exe,
    [string]$Baseline,
    [string]$Setup,
    [string[]]$MustFail = @('user-app-winc', 'user-app-vscode', 'custom-link', 'custom-dead', 'start-in', 'failure-notice',
        'single-instance', 'autostart', 'config-file', 'clean-machine'),
    [int]$TimeoutMinutes = 25
)
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path "$PSScriptRoot\..\..").Path
$stage = "$repo\target\sandbox"
$sandbox = "$env:SystemRoot\System32\WindowsSandbox.exe"
if (-not (Test-Path $sandbox)) { throw '没有 Windows Sandbox。请在“启用或关闭 Windows 功能”里打开它。' }
if (Get-Process WindowsSandboxRemoteSession, WindowsSandboxClient -ErrorAction SilentlyContinue) { throw '已有一个沙箱在运行，请先关闭它。' }

$session = (Get-Process -Id $PID).SessionId
if (Get-Process LogonUI -ErrorAction SilentlyContinue | Where-Object SessionId -eq $session) { throw '本机锁着屏，沙箱收不到键盘鼠标。请解锁后再跑，并保持解锁。' }

if ($Exe) { $Exe = (Resolve-Path $Exe).Path }
else {
    # 单独的输出目录：正在运行的 LunaSeek 会锁住 target\release\lunaseek.exe
    cargo build --release --locked -p lunaseek --manifest-path "$repo\Cargo.toml" --target-dir "$repo\target\verify"
    if ($LASTEXITCODE) { throw '编译失败' }
    $Exe = "$repo\target\verify\release\lunaseek.exe"
}

foreach ($dir in 'in', 'out', 'bin') { if (Test-Path "$stage\$dir") { Remove-Item "$stage\$dir" -Recurse -Force } }
New-Item -ItemType Directory -Force "$stage\in\crt", "$stage\in\unit", "$stage\out" | Out-Null
# 和安装包、便携包用同一个脚本凑文件，测的就是用户拿到的那份
& "$repo\.github\scripts\stage-windows.ps1" -Exe $Exe -Destination "$stage\bin\current"
Copy-Item "$PSScriptRoot\guest.ps1" "$stage\in\"
Copy-Item "$env:SystemRoot\System32\vcruntime140.dll", "$env:SystemRoot\System32\vcruntime140_1.dll", "$env:SystemRoot\System32\msvcp140.dll" "$stage\in\crt\"

# 单元测试也在沙箱里跑一遍：换一台干净机器还能过，说明没有依赖本机装了什么
$built = cargo test --workspace --locked --no-run --message-format=json --manifest-path "$repo\Cargo.toml" --target-dir "$repo\target\verify"
if ($LASTEXITCODE) { throw '单元测试编译失败' }
$built | Where-Object { $_ -like '{*' } | ForEach-Object { $_ | ConvertFrom-Json } | Where-Object { $_.executable -and $_.profile.test } |
    ForEach-Object { Copy-Item $_.executable "$stage\in\unit\$($_.target.name).exe" }
Copy-Item "$stage\bin\current\*.dll" "$stage\in\unit\"
if ($Setup) { Copy-Item $Setup "$stage\in\setup.exe" }

$plan = @()
if ($Baseline) {
    New-Item -ItemType Directory -Force "$stage\bin\$Baseline" | Out-Null
    $zip = "$stage\$Baseline.zip"
    if (-not (Test-Path $zip)) {
        gh release download $Baseline --pattern 'lunaseek-windows-x86_64-portable.zip' --output $zip
        if ($LASTEXITCODE) { throw "下载 $Baseline 失败" }
    }
    Expand-Archive $zip "$stage\bin\$Baseline" -Force
    $plan += @{ build = $Baseline; identity = 'other-admin' }
}
$plan += @{ build = 'current'; identity = 'same-user' }, @{ build = 'current'; identity = 'other-admin' }
ConvertTo-Json @($plan) | Set-Content "$stage\in\plan.json" -Encoding UTF8

function Folder($HostPath, $Guest, $ReadOnly) { "<MappedFolder><HostFolder>$HostPath</HostFolder><SandboxFolder>$Guest</SandboxFolder><ReadOnly>$ReadOnly</ReadOnly></MappedFolder>" }
@"
<Configuration>
  <VGpu>Enable</VGpu><Networking>Disable</Networking><ClipboardRedirection>Disable</ClipboardRedirection>
  <MappedFolders>$(Folder "$stage\in" 'C:\e2e\in' 'true')$(Folder "$stage\bin" 'C:\e2e\bin' 'true')$(Folder "$stage\out" 'C:\e2e\out' 'false')</MappedFolders>
  <LogonCommand><Command>powershell.exe -NoProfile -WindowStyle Hidden -ExecutionPolicy Bypass -File C:\e2e\in\guest.ps1</Command></LogonCommand>
</Configuration>
"@ | Set-Content "$stage\e2e.wsb" -Encoding UTF8

Write-Host '沙箱已启动。测试期间不要锁屏，也不要点沙箱窗口，键盘鼠标由脚本控制。'
Start-Process $sandbox -ArgumentList "`"$stage\e2e.wsb`""
$clock = [Diagnostics.Stopwatch]::StartNew()
while (-not (Test-Path "$stage\out\done.txt") -and $clock.Elapsed.TotalMinutes -lt $TimeoutMinutes) { Start-Sleep 2 }
$finished = Test-Path "$stage\out\done.txt"
Get-Process WindowsSandboxRemoteSession, WindowsSandboxClient -ErrorAction SilentlyContinue | Stop-Process -Force

if (Test-Path "$stage\out\fatal.txt") { throw "沙箱测试中断：$(Get-Content "$stage\out\fatal.txt" -Raw -Encoding UTF8)" }
if (-not (Test-Path "$stage\out\results.json")) { throw "没有拿到结果，见 $stage\out\guest.log" }
$results = Get-Content "$stage\out\results.json" -Raw -Encoding UTF8 | ConvertFrom-Json

$bad = 0
foreach ($group in $results | Group-Object build, identity) {
    Write-Host "`n== $($group.Name)"
    foreach ($case in $group.Group) {
        $isBaseline = $Baseline -and $case.build -eq $Baseline
        $status = if ($isBaseline -and $MustFail -contains $case.id) { if ($case.passed) { 'NOT REPRODUCED' } else { 'REPRODUCED' } }
        elseif ($isBaseline) { if ($case.passed) { 'pass' } else { 'fail (baseline)' } }
        elseif ($case.knownGap) { if ($case.passed) { 'GAP CLOSED' } else { 'KNOWN GAP' } }
        elseif ($case.passed) { 'PASS' } else { 'FAIL' }
        if ($status -in 'FAIL', 'NOT REPRODUCED') { $bad++ }
        Write-Host ('{0,-16} {1,-18} §{2,-5} {3} {4}' -f $status, $case.id, $case.requirement, $case.name, $(if ($case.detail) { "— $($case.detail)" }))
    }
}
if (-not $finished) { Write-Host "`n超时：用例没有跑完"; $bad++ }
foreach ($expected in $plan) {
    if (-not ($results | Where-Object { $_.build -eq $expected.build -and $_.identity -eq $expected.identity -and $_.id -eq 'clean-machine' })) {
        Write-Host "没有跑完：$($expected.build) / $($expected.identity)"; $bad++
    }
}
Get-Content "$stage\out\guest.log" -Encoding UTF8 | Where-Object { $_ -like 'SKIP*' } | Write-Host
Write-Host "`n用时 $([int]$clock.Elapsed.TotalSeconds) 秒，问题 $bad 个。截图和日志在 $stage\out"
exit [int]($bad -gt 0)
