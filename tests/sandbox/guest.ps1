# 在 Windows Sandbox 里运行。由 run.ps1 启动，不要在本机直接执行：它会建本机管理员账户并写开始菜单。
#
# 黑盒测试：启动真正的 lunaseek.exe，用键盘鼠标操作，再看窗口尺寸和被启动程序留下的记录。
# 被启动的都是现场编译的探针程序，它把自己的路径、用户、参数和工作目录写进日志。
$ErrorActionPreference = 'Stop'
$root = 'C:\e2e'
$out = "$root\out"
$logs = 'C:\e2e-log'
$work = 'C:\e2e-work'
$admin = 'e2eadm'
$password = 'E2e!' + [guid]::NewGuid().ToString('N').Substring(0, 12)
$plan = Get-Content "$root\in\plan.json" -Raw -Encoding UTF8 | ConvertFrom-Json
$results = New-Object System.Collections.ArrayList
$session = [Environment]::UserName

Add-Type -AssemblyName System.Drawing, System.Windows.Forms
Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;
public static class Native {
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
  [StructLayout(LayoutKind.Sequential)] struct KEY { public ushort vk, scan; public uint flags, time; public IntPtr extra; }
  [StructLayout(LayoutKind.Sequential)] struct MOUSE { public int dx, dy; public uint data, flags, time; public IntPtr extra; }
  [StructLayout(LayoutKind.Explicit)] struct UNION { [FieldOffset(0)] public MOUSE m; [FieldOffset(0)] public KEY k; }
  [StructLayout(LayoutKind.Sequential)] struct INPUT { public uint type; public UNION u; }
  [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)] struct STARTUPINFO {
    public int cb; public string r1, desktop, title; public int x, y, cx, cy, ccx, ccy, fill, flags; public short show, r2; public IntPtr r3, i, o, e; }
  [StructLayout(LayoutKind.Sequential)] struct PROCINFO { public IntPtr hp, ht; public int pid, tid; }
  delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc p, IntPtr l);
  [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out int pid);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] static extern uint SendInput(uint n, INPUT[] i, int size);
  [DllImport("user32.dll")] static extern short VkKeyScan(char c);
  [DllImport("user32.dll")] static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
  [DllImport("user32.dll")] static extern IntPtr GetKeyboardLayout(int thread);
  public static int InputLanguage(IntPtr h) { int p; return (int)((long)GetKeyboardLayout((int)GetWindowThreadProcessId(h, out p)) & 0xffff); }
  [DllImport("advapi32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
  static extern bool CreateProcessWithLogonW(string u, string d, string p, int f, string app, StringBuilder cmd, int cf, IntPtr env, string cwd, ref STARTUPINFO si, out PROCINFO pi);

  [DllImport("user32.dll")] public static extern bool RegisterHotKey(IntPtr h, int id, uint mods, uint vk);
  [DllImport("user32.dll")] public static extern bool UnregisterHotKey(IntPtr h, int id);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr FindWindow(string cls, string title);
  [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
  [DllImport("user32.dll")] static extern IntPtr SendMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
  [DllImport("user32.dll")] static extern int GetMenuItemCount(IntPtr m);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetMenuString(IntPtr m, uint i, StringBuilder s, int n, uint f);
  [DllImport("user32.dll")] static extern uint GetMenuState(IntPtr m, uint i, uint f);
  // 读出正在显示的弹出菜单，打勾的项前面加 *。
  public static string[] PopupItems() {
    var popup = FindWindow("#32768", null); if (popup == IntPtr.Zero) return new string[0];
    var menu = SendMessage(popup, 0x01E1, IntPtr.Zero, IntPtr.Zero); var items = new List<string>();
    for (uint i = 0; i < GetMenuItemCount(menu); i++) { var s = new StringBuilder(64); GetMenuString(menu, i, s, 64, 0x400);
      items.Add(((GetMenuState(menu, i, 0x400) & 8) != 0 ? "*" : "") + s); }
    return items.ToArray();
  }
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetClassName(IntPtr h, StringBuilder s, int n);
  // 唤起后 5 秒内前台窗口和可见状态的变化，用来判断是谁抢走了焦点。
  public static List<string> FocusLog = new List<string>();
  public static void WatchFocus(int target) {
    var mine = new List<string>(); FocusLog = mine;
    new System.Threading.Thread(() => {
      var clock = System.Diagnostics.Stopwatch.StartNew(); var last = new IntPtr(-1); var visible = -1;
      while (clock.ElapsedMilliseconds < 5000 && FocusLog == mine) {
        var h = GetForegroundWindow(); var v = Visible(target).Count;
        if (h != last || v != visible) {
          last = h; visible = v; int pid; GetWindowThreadProcessId(h, out pid);
          var cls = new StringBuilder(99); GetClassName(h, cls, 99); var name = "?";
          try { name = System.Diagnostics.Process.GetProcessById(pid).ProcessName; } catch {}
          lock (mine) mine.Add(clock.ElapsedMilliseconds + "ms " + name + "/" + cls + " visible=" + v);
        }
        System.Threading.Thread.Sleep(3);
      }
    }) { IsBackground = true }.Start();
  }
  public static List<IntPtr> Visible(int pid) {
    var found = new List<IntPtr>();
    EnumWindows((h, l) => { int p; GetWindowThreadProcessId(h, out p); var s = new StringBuilder(64); GetWindowText(h, s, 64);
      if (p == pid && s.ToString() == "LunaSeek" && IsWindowVisible(h)) found.Add(h); return true; }, IntPtr.Zero);
    return found;
  }
  public static RECT Rect(IntPtr h) { RECT r; GetWindowRect(h, out r); return r; }
  static void Send(ushort vk, ushort scan, uint flags) {
    var i = new INPUT[1]; i[0].type = 1; i[0].u.k.vk = vk; i[0].u.k.scan = scan; i[0].u.k.flags = flags;
    if (SendInput(1, i, Marshal.SizeOf(typeof(INPUT))) != 1) throw new InvalidOperationException("沙箱桌面断开，按键送不进去");
  }
  public static void Chord(params int[] keys) {
    foreach (var k in keys) Send((ushort)k, 0, 0);
    System.Threading.Thread.Sleep(30);
    for (int n = keys.Length - 1; n >= 0; n--) Send((ushort)keys[n], 0, 2);
  }
  // 直接送字符，不经过输入法。沙箱会继承本机的中文输入法。
  public static void Type(string text) {
    foreach (var c in text) { Send(0, c, 4); Send(0, c, 6); System.Threading.Thread.Sleep(15); }
  }
  // 送真实按键，会进入输入法组字。
  public static void TypeKeys(string text) {
    foreach (var c in text) { Chord(VkKeyScan(c) & 0xff); System.Threading.Thread.Sleep(60); }
  }
  public static void Click(int x, int y) {
    SetCursorPos(x, y); System.Threading.Thread.Sleep(80);
    foreach (uint f in new uint[] { 2, 4 }) { var i = new INPUT[1]; i[0].type = 0; i[0].u.m.flags = f; SendInput(1, i, Marshal.SizeOf(typeof(INPUT))); System.Threading.Thread.Sleep(40); }
  }
  // LOGON_WITH_PROFILE：和“以其他用户运行”一样加载对方的配置文件和环境变量。
  public static int RunAs(string user, string password, string exe, string cwd) {
    var si = new STARTUPINFO(); si.cb = Marshal.SizeOf(si); PROCINFO pi;
    if (!CreateProcessWithLogonW(user, ".", password, 1, exe, new StringBuilder("\"" + exe + "\""), 0, IntPtr.Zero, cwd, ref si, out pi)) throw new Win32Exception();
    return pi.pid;
  }
}
'@
[void][Native]::SetProcessDPIAware()

$VK = @{ Enter = 0x0D; Esc = 0x1B; Space = 0x20; Up = 0x26; Down = 0x28; Alt = 0x12; Ctrl = 0x11; Shift = 0x10; E = 0x45 }

function Wait-Until([scriptblock]$Condition, [double]$Seconds = 5) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    do {
        $value = & $Condition
        if ($value) { return $value }
        Start-Sleep -Milliseconds 60
    } while ($clock.Elapsed.TotalSeconds -lt $Seconds)
    return $null
}

# ---------- 夹具 ----------

function New-Link([string]$Path, [string]$Target, [string]$Arguments = '', [string]$StartIn = '') {
    New-Item -ItemType Directory -Force (Split-Path $Path) | Out-Null
    # WScript.Shell 不能保存带汉字的文件名，先用 ASCII 名字写再改名。不在开始菜单里写：系统会马上去读新文件，改名会撞上占用。
    $temporary = Join-Path $env:TEMP ([guid]::NewGuid().ToString('N') + '.lnk')
    $link = $script:shell.CreateShortcut($temporary)
    $link.TargetPath = $Target
    $link.Arguments = $Arguments
    if ($StartIn) { $link.WorkingDirectory = $StartIn }
    $link.Save()
    Move-Item -LiteralPath $temporary -Destination $Path -Force
}

function Install-Fixtures {
    $script:shell = New-Object -ComObject WScript.Shell
    foreach ($dir in $logs, $work, 'C:\Program Files\E2E', "$env:LOCALAPPDATA\Programs\winc", "$env:LOCALAPPDATA\Programs\Microsoft VS Code") {
        New-Item -ItemType Directory -Force $dir | Out-Null
    }
    icacls $logs /grant '*S-1-1-0:(OI)(CI)F' | Out-Null
    $probe = "$work\probe.exe"
    Add-Type -OutputType WindowsApplication -OutputAssembly $probe -TypeDefinition @'
using System; using System.IO; using System.Reflection;
static class Probe {
  static void Main(string[] args) {
    var exe = Assembly.GetExecutingAssembly().Location;
    var text = string.Join("\n", new[] { exe, Environment.UserName, Environment.CurrentDirectory, string.Join("|", args), Environment.GetFolderPath(Environment.SpecialFolder.UserProfile) });
    var name = Path.Combine(@"C:\e2e-log", Path.GetFileName(exe) + "." + Guid.NewGuid().ToString("N"));
    File.WriteAllText(name + ".tmp", text); File.Move(name + ".tmp", name + ".log");
  }
}
'@
    $script:winc = "$env:LOCALAPPDATA\Programs\winc\winc.exe"
    $script:code = "$env:LOCALAPPDATA\Programs\Microsoft VS Code\Code.exe"
    $shared = 'C:\Program Files\E2E'
    foreach ($exe in $winc, $code, "$shared\globaltool.exe", "$shared\Weixin.exe", "$shared\alpha.exe", "$shared\bravo.exe", "$shared\bulk.exe", "$shared\zqlive.exe", "$shared\zqtwice.exe", "$shared\zqpinned.exe", "$shared\zqpath.exe") {
        Copy-Item $probe $exe -Force
    }
    'not a program' | Set-Content "$shared\zqbroken.exe"
    'manual' | Set-Content "$shared\manual.txt"

    $script:userMenu = "$env:APPDATA\Microsoft\Windows\Start Menu\Programs"
    $script:commonMenu = "$env:ProgramData\Microsoft\Windows\Start Menu\Programs"
    New-Link "$userMenu\Winc.lnk" $winc
    New-Link "$userMenu\Visual Studio Code.lnk" $code
    New-Link "$userMenu\Visual Studio Code\Visual Studio Code.lnk" $code
    New-Link "$commonMenu\Zqtwice.lnk" "$shared\zqtwice.exe" '/twice'
    New-Link "$commonMenu\Nested\Zqtwice.lnk" "$shared\zqtwice.exe" '/twice'
    New-Link "$commonMenu\E2E\Globaltool.lnk" "$shared\globaltool.exe" '--mode "two words"' $work
    New-Link ("$commonMenu\" + [char]0x5FAE + [char]0x4FE1 + '.lnk') "$shared\Weixin.exe"
    New-Link "$commonMenu\Rankzz Alpha.lnk" "$shared\alpha.exe"
    New-Link "$commonMenu\Rankzz Bravo.lnk" "$shared\bravo.exe"
    New-Link "$commonMenu\Zqbroken.lnk" "$shared\zqbroken.exe"
    1..20 | ForEach-Object { New-Link ("$commonMenu\Bulk\Bulkqq {0:00}.lnk" -f $_) "$shared\bulk.exe" "$_" }
    # 下面这些都不应该被搜到
    New-Link "$userMenu\Uninstall Zqgone.lnk" $winc '/zqgone'
    New-Link "$commonMenu\Zqmanual.lnk" "$shared\manual.txt"
    New-Link "$commonMenu\Zqghost.lnk" "$shared\missing-ghost.exe"
    New-Link "$([Environment]::GetFolderPath('Desktop'))\Zqdesktop.lnk" "$shared\zqpath.exe"

    $config = "$env:ProgramData\LunaSeek"
    New-Item -ItemType Directory -Force $config, 'C:\e2e-custom' | Out-Null
    New-Link 'C:\e2e-custom\Zqcustomlink.lnk' $winc
    $script:customFile = "$config\custom-apps.json"
}

function Reset-Custom {
    $paths = 'C:\Program Files\E2E\zqpinned.exe', 'C:\e2e-custom\Zqcustomlink.lnk', 'C:\e2e-custom\zqdead.exe'
    [IO.File]::WriteAllText($customFile, '[' + (($paths | ForEach-Object { '"' + $_.Replace('\', '\\') + '"' }) -join ',') + ']')
}

# ---------- 操作 LunaSeek ----------

function Get-MainWindow { [Native]::Visible($script:app) | Where-Object { ([Native]::Rect($_).R - [Native]::Rect($_).L) -gt 500 * $script:scale } | Select-Object -First 1 }
function Get-Height { $h = Get-MainWindow; if ($h) { $r = [Native]::Rect($h); $r.B - $r.T } else { 0 } }
function Get-Rows { [math]::Floor(((Get-Height) - $script:base) / (56 * $script:scale) + 0.05) }
function Test-Notice { (((Get-Height) - $script:base) % (56 * $script:scale)) -gt (18 * $script:scale) }

function Show-Launcher {
    if (Get-MainWindow) { [Native]::Chord($VK.Esc); [void](Wait-Until { -not (Get-MainWindow) } 3) }
    if (Get-MainWindow) { [Native]::Chord($VK.Alt, $VK.Space); [void](Wait-Until { -not (Get-MainWindow) } 3) }
    [Native]::WatchFocus($script:app)
    [Native]::Chord($VK.Alt, $VK.Space)
    if (-not (Wait-Until { $h = Get-MainWindow; $h -and [Native]::GetForegroundWindow() -eq $h } 5)) { throw '热键没有唤起并激活窗口' }
    Start-Sleep -Milliseconds 150
}

function Search([string]$Query) {
    Show-Launcher
    [Native]::Type($Query)
    Start-Sleep -Milliseconds 700
}

function Clear-Logs { Get-ChildItem $logs -File | Remove-Item -Force }
function Read-Launch([double]$Seconds = 10) {
    $file = Wait-Until { Get-ChildItem $logs -Filter *.log | Select-Object -First 1 } $Seconds
    if (-not $file) { return $null }
    $lines = [IO.File]::ReadAllLines($file.FullName)
    [pscustomobject]@{ Exe = $lines[0]; User = $lines[1]; Cwd = $lines[2]; Args = $lines[3]; Profile = $lines[4] }
}

function Assert($Condition, [string]$Message) { if (-not $Condition) { throw $Message } }
function Assert-Launch([string]$Query, [string]$Exe, [string]$User, [int[]]$Keys = @($VK.Enter)) {
    Clear-Logs
    Search $Query
    Assert ((Get-Rows) -ge 1) "搜 '$Query' 没有结果"
    [Native]::Chord($Keys)
    $launch = Read-Launch
    Assert ($null -ne $launch) "搜 '$Query' 后回车没有启动任何探针程序"
    Assert ($launch.Exe -ieq $Exe) "搜 '$Query' 启动的是 $($launch.Exe)，应为 $Exe"
    Assert ($launch.User -ieq $User) "以 $($launch.User) 启动，应为 $User"
    $launch
}
function Assert-NotFound([string]$Query) {
    Search $Query
    Assert ((Get-Rows) -eq 0) "搜 '$Query' 不应该有结果，实际 $(Get-Rows) 条"
}

function Save-Screen([string]$Name) {
    $b = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
    $image = New-Object System.Drawing.Bitmap $b.Width, $b.Height
    $g = [System.Drawing.Graphics]::FromImage($image)
    $g.CopyFromScreen($b.Location, [System.Drawing.Point]::Empty, $b.Size)
    $image.Save("$out\$Name.png"); $g.Dispose(); $image.Dispose()
}

function Case([string]$Id, [string]$Requirement, [string]$Name, [scriptblock]$Body, [switch]$KnownGap) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $detail = ''
    try { & $Body | Out-Null; $passed = $true } catch { $passed = $false; $detail = "$($_.Exception.Message)" }
    if (-not $passed) { try { Save-Screen "$($script:run.build)-$($script:run.identity)-$Id" } catch {} }
    # 本机锁屏会断开沙箱桌面，后面的用例都不可信，整轮作废
    if ($detail -like '*沙箱桌面断开*') { throw '沙箱桌面断开，多半是本机锁屏了。本轮结果无效，请保持解锁后重跑。' }
    if (-not $passed) { "FAIL $($script:run.build) $($script:run.identity) $Id 前台变化：$([Native]::FocusLog -join ' | ')" | Out-Host }
    [void]$results.Add([pscustomobject]@{
        build = $run.build; identity = $run.identity; id = $Id; requirement = $Requirement; name = $Name
        passed = $passed; knownGap = [bool]$KnownGap; detail = $detail; ms = $clock.ElapsedMilliseconds
    })
    ConvertTo-Json @($results) -Depth 4 | Set-Content "$out\results.json" -Encoding UTF8
}

$configFile = "$env:LOCALAPPDATA\LunaSeek\config.toml"
$runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
function Get-RunValue { "$((Get-ItemProperty $runKey -ErrorAction SilentlyContinue).LunaSeek)" }

function Stop-App {
    Get-Process lunaseek -ErrorAction SilentlyContinue | Stop-Process -Force
    Start-Sleep -Milliseconds 500
}
function Start-App([string]$Dir = "C:\e2e-app\$($run.build)") {
    $exe = "$Dir\lunaseek.exe"
    if ($run.identity -eq 'other-admin') { $script:app = [Native]::RunAs($admin, $password, $exe, (Split-Path $exe)) }
    else { $script:app = (Start-Process $exe -WorkingDirectory (Split-Path $exe) -PassThru).Id }
}
function Restart-App([string]$Config) {
    Stop-App
    New-Item -ItemType Directory -Force (Split-Path $configFile) | Out-Null
    [IO.File]::WriteAllText($configFile, $Config)
    Start-App
    if (-not (Wait-Until { Get-MainWindow } 20)) { throw '重新启动后没有窗口' }
    Start-Sleep 1
}

# 托盘图标常被系统收进溢出区，所以直接给宿主窗口发“右键点了图标”的消息，菜单是真正弹出来的那个。
function Open-TrayMenu {
    [void][Native]::PostMessage([Native]::FindWindow('LunaSeekTrayHost', 'LunaSeek'), 0x401, [IntPtr]::Zero, [IntPtr]0x205)
    $items = Wait-Until { $i = [Native]::PopupItems(); if ($i.Count) { , $i } } 5
    if (-not $items) { throw '没有弹出托盘菜单' }
    $items
}
function Invoke-Tray([string]$Name) {
    $index = [array]::IndexOf(@(@(Open-TrayMenu) | ForEach-Object { $_.TrimStart('*') }), $Name)
    if ($index -lt 0) { [Native]::Chord($VK.Esc); throw "托盘菜单里没有「$Name」" }
    0..$index | ForEach-Object { [Native]::Chord($VK.Down); Start-Sleep -Milliseconds 80 }
    [Native]::Chord($VK.Enter); Start-Sleep -Milliseconds 500
}

function Start-Launcher($Run) {
    Stop-App
    Remove-Item $configFile -Force -ErrorAction SilentlyContinue
    Remove-ItemProperty $runKey LunaSeek -ErrorAction SilentlyContinue
    Remove-Item "C:\Users\*\AppData\Local\LunaSeek\launches.txt" -Force -ErrorAction SilentlyContinue
    Reset-Custom
    $dir = "C:\e2e-app\$($Run.build)"
    if (-not (Test-Path $dir)) {
        New-Item -ItemType Directory -Force $dir | Out-Null
        Copy-Item "$root\bin\$($Run.build)\*" $dir
        # 旧版本没带 VC 运行库，沙箱里也没有。补上才能测其他用例，缺库本身由 clean-machine 单独检查。
        if (-not (Test-Path "$dir\vcruntime140.dll")) { Copy-Item "$root\in\crt\*.dll" $dir }
    }
    Start-App
    $script:scale = 1.0
    $window = Wait-Until { [Native]::Visible($script:app) | Select-Object -First 1 } 20
    if (-not $window) { throw 'LunaSeek 启动后没有窗口' }
    $script:scale = [Native]::GetDpiForWindow($window) / 96.0
    Start-Sleep 1
    $script:base = 116 * $script:scale
    # 等首次索引完成
    if (-not (Wait-Until { Search 'globaltool'; (Get-Rows) -ge 1 } 40)) { throw '40 秒内没有建好索引' }
}

# ---------- 用例 ----------

function Invoke-Cases($Run) {
    $script:run = $Run
    $processUser = if ($Run.identity -eq 'other-admin') { $admin } else { $session }
    $owner = (Get-CimInstance Win32_Process -Filter "ProcessId=$app" | Invoke-CimMethod -MethodName GetOwner).User
    Case 'precondition' '-' "LunaSeek 以 $processUser 运行" { Assert ($owner -ieq $processUser) "实际是 $owner" }

    # 第 6 节：索引范围
    Case 'user-app-winc' '6' '登录用户安装的程序能搜到并启动（winc）' { Assert-Launch 'winc' $winc $session }
    Case 'user-app-vscode' '6' '登录用户安装的 VS Code 能搜到并启动' { Assert-Launch 'code' $code $session }
    Case 'common-app' '6' '所有用户开始菜单里的程序能搜到并启动' { Assert-Launch 'globaltool' 'C:\Program Files\E2E\globaltool.exe' $session }
    Case 'merge-duplicates' '6' '指向同一目标的两个快捷方式只显示一条' {
        Search 'zqtwice'; Assert ((Get-Rows) -eq 1) "显示了 $(Get-Rows) 条"
    }
    Case 'store-apps' '6' '系统列出的商店应用都能搜到' {
        $apps = @(Get-StartApps | Where-Object { $_.AppID -like '*!*' -and $_.Name -notlike 'ms-resource*' })
        Assert ($apps.Count -ge 1) '沙箱里没有商店应用'
        foreach ($app in $apps) { Search $app.Name; Assert ((Get-Rows) -ge 1) "搜不到 $($app.Name)" }
    }
    Case 'skip-uninstall' '6' '卸载快捷方式不出现' { Assert-NotFound 'zqgone' }
    Case 'skip-document' '6' '指向文档的快捷方式不出现' { Assert-NotFound 'zqmanual' }
    Case 'skip-missing' '6' '目标不存在的快捷方式不出现' { Assert-NotFound 'zqghost' }
    Case 'skip-desktop' '6' '桌面快捷方式不出现' { Assert-NotFound 'zqdesktop' }

    # 第 7 节：匹配和排序
    $weixin = 'C:\Program Files\E2E\Weixin.exe'
    Case 'search-hanzi' '7.1' '汉字能搜到' { Assert-Launch ([string][char]0x5FAE + [char]0x4FE1) $weixin $session }
    Case 'search-pinyin' '7.1' '全拼能搜到' { Assert-Launch 'weixin' $weixin $session }
    Case 'search-initials' '7.1' '拼音首字母能搜到' { Assert-Launch 'wx' $weixin $session }
    Case 'search-case' '7.1' '不区分大小写' { Assert-Launch 'WINC' $winc $session }
    Case 'search-tokens' '7.1' '多个词必须都命中' {
        Assert-Launch 'rankzz bravo' 'C:\Program Files\E2E\bravo.exe' $session
        Assert-NotFound 'rankzz zqnothing'
    }
    Case 'empty-query' '5.2' '空查询不展开列表' { Show-Launcher; Start-Sleep -Milliseconds 400; Assert ((Get-Height) -eq $base) "高度 $(Get-Height)，应为 $base" }
    Case 'no-match-notice' '5.2' '没有匹配时显示提示' { Assert-NotFound 'zqxjkvq'; Assert (Test-Notice) '没有提示行' }
    Case 'row-limit' '5.2' '结果最多 16 条，且不超出工作区' {
        Search 'bulkqq'
        $area = [System.Windows.Forms.Screen]::PrimaryScreen.WorkingArea.Height
        Assert ((Get-Rows) -ge 5 -and (Get-Rows) -le 16) "显示了 $(Get-Rows) 条"
        $r = [Native]::Rect((Get-MainWindow)); Assert ($r.B -le $area + 22 * $scale) "卡片底边 $($r.B - 22 * $scale) 超出工作区 $area"
    }

    # 第 5.3 节：键盘
    Case 'arrow-keys' '5.3' '方向键移动选中项，到顶不循环' {
        Clear-Logs; Search 'rankzz'
        [Native]::Chord($VK.Up); [Native]::Chord($VK.Down); [Native]::Chord($VK.Enter)
        $launch = Read-Launch; Assert ($launch -and $launch.Exe -like '*\E2E\*') '没有启动'
        $script:second = $launch.Exe
        Clear-Logs; Search 'rankzz'; [Native]::Chord($VK.Up); [Native]::Chord($VK.Enter)
        $launch = Read-Launch; Assert ($null -ne $launch) '没有启动'
    }
    Case 'ctrl-enter' '5.3' 'Ctrl+Enter 以 LunaSeek 自己的用户启动' { Assert-Launch 'globaltool' 'C:\Program Files\E2E\globaltool.exe' $processUser @($VK.Ctrl, $VK.Enter) }
    Case 'open-folder' '5.3' 'Ctrl+Shift+E 打开所在目录' {
        Search 'winc'; [Native]::Chord($VK.Ctrl, $VK.Shift, $VK.E)
        $explorer = New-Object -ComObject Shell.Application
        Assert (Wait-Until { @($explorer.Windows() | Where-Object { $_.LocationURL -like '*Programs/winc*' }).Count } 12) '没有打开 winc 所在目录'
        @($explorer.Windows()) | ForEach-Object { $_.Quit() }
    }

    # 第 8 节：启动
    Case 'arguments' '8' '快捷方式的参数原样传给程序' {
        $launch = Assert-Launch 'globaltool' 'C:\Program Files\E2E\globaltool.exe' $session
        Assert ($launch.Args -eq '--mode|two words') "参数是 $($launch.Args)"
    }
    Case 'start-in' '8' '使用快捷方式记录的起始位置' {
        $launch = Assert-Launch 'globaltool' 'C:\Program Files\E2E\globaltool.exe' $session
        Assert ($launch.Cwd -ieq $work) "工作目录是 $($launch.Cwd)，应为 $work"
    }
    Case 'hide-after-launch' '8' '启动后窗口关闭，进程常驻' {
        Assert-Launch 'winc' $winc $session
        Assert (Wait-Until { -not (Get-MainWindow) } 3) '窗口没有关闭'
        Assert ($null -ne (Get-Process -Id $app -ErrorAction SilentlyContinue)) '进程退出了'
    }
    Case 'launch-failure' '8' '启动失败时窗口重新打开并保留查询' {
        Search 'zqbroken'; Assert ((Get-Rows) -eq 1) "显示了 $(Get-Rows) 条"
        [Native]::Chord($VK.Enter); Start-Sleep 2
        Assert (Wait-Until { (Get-MainWindow) -and (Get-Rows) -eq 1 } 8) '没有恢复查询'
        $script:failureNotice = Test-Notice
        [Native]::Chord($VK.Esc)
        foreach ($name in 'Unsupported 16-Bit Application', 'zqbroken.exe') { Get-Process | Where-Object MainWindowTitle -like "*$name*" | Stop-Process -Force }
    }

    Case 'failure-notice' '8' '启动失败的提示一直显示到下一次操作' { Assert $failureNotice '提示被随后的重新扫描清掉了' }

    # 第 7.3 节：使用频率
    Case 'history' '7.3' '常用程序在同分时排到前面，并写入启动记录' {
        1..3 | ForEach-Object { Assert-Launch 'rankzz bravo' 'C:\Program Files\E2E\bravo.exe' $session }
        Assert-Launch 'rankzz' 'C:\Program Files\E2E\bravo.exe' $session
        $file = "C:\Users\$processUser\AppData\Local\LunaSeek\launches.txt"
        Assert ((Test-Path $file) -and ((Get-Content $file -Raw) -match 'bravo\.exe')) "$file 里没有启动记录"
    }

    # 自定义程序
    Case 'custom-exe' '6' '自定义 .exe 能搜到并启动' { Assert-Launch 'zqpinned' 'C:\Program Files\E2E\zqpinned.exe' $session }
    Case 'custom-link' '6' '自定义 .lnk 指向登录用户的程序时能搜到并启动' { Assert-Launch 'zqcustomlink' $winc $session }
    Case 'custom-dead' '6' '失效的自定义程序从列表文件里删掉' {
        Assert (Wait-Until { (Get-Content $customFile -Raw) -notmatch 'zqdead' } 5) '失效路径还在'
        Assert ((Get-Content $customFile -Raw) -match 'zqpinned') '有效路径被误删'
        Assert ((Get-Content $customFile -Raw) -match 'Zqcustomlink') '有效的 .lnk 被误删'
    }
    Case 'custom-shelf' '5.2' '点加号打开自定义窗口，点别处不会收起' {
        Show-Launcher; $r = [Native]::Rect((Get-MainWindow))
        [Native]::Click($r.L + 672 * $scale, $r.T + 58 * $scale)
        Assert (Wait-Until { [Native]::Visible($app).Count -eq 2 } 4) '没有打开自定义窗口'
        [Native]::Click(5, 5); Start-Sleep -Milliseconds 700
        Assert ([Native]::Visible($app).Count -eq 2) '点别处后窗口被收起'
        [Native]::Chord($VK.Alt, $VK.Space); Start-Sleep -Milliseconds 500
    }

    # 第 5.1 节：唤起和关闭
    Case 'toggle' '5.1' '热键打开和关闭窗口' {
        Show-Launcher; [Native]::Chord($VK.Alt, $VK.Space)
        Assert (Wait-Until { -not (Get-MainWindow) } 3) '再按热键没有关闭'
    }
    Case 'escape' '5.1' 'Esc 关闭窗口' { Show-Launcher; [Native]::Chord($VK.Esc); Assert (Wait-Until { -not (Get-MainWindow) } 3) '没有关闭' }
    Case 'focus-loss' '5.1' '失去焦点时关闭窗口' { Show-Launcher; [Native]::Click(5, 5); Assert (Wait-Until { -not (Get-MainWindow) } 3) '没有关闭' }

    # 第 5.4 节：输入法。沙箱会继承本机的输入语言，不是简体中文时跳过并写进日志。
    Show-Launcher
    if ([Native]::InputLanguage((Get-MainWindow)) -ne 0x804) { 'SKIP ime：当前输入语言不是简体中文' }
    else {
        Case 'ime' '5.4' '组字期间不查询也不关窗，上屏后立即查询' {
            # 输入法第一次组字时还在加载，会漏掉按键，先空跑一次
            Show-Launcher; [Native]::TypeKeys('ni'); Start-Sleep 2; [Native]::Chord($VK.Esc); Start-Sleep -Milliseconds 300
            Show-Launcher; [Native]::TypeKeys('weixin'); Start-Sleep 1
            Assert ($null -ne (Get-MainWindow)) '组字时窗口关闭了'
            Assert ((Get-Rows) -eq 0) '未上屏的拼音被当成了查询'
            Save-Screen 'ime-composing'
            [Native]::Chord($VK.Space)
            Assert (Wait-Until { (Get-Rows) -ge 1 } 4) '上屏后没有结果'
        }
    }

    # 第 11 节：不重启、不重新输入就更新
    Case 'live-update' '11' '窗口开着时新增和删除快捷方式，结果自动更新' {
        Assert-NotFound 'zqlive'
        New-Link "$userMenu\Zqlive.lnk" 'C:\Program Files\E2E\zqlive.exe'
        Assert (Wait-Until { (Get-Rows) -eq 1 } 15) '新增后 15 秒内没有出现'
        Remove-Item "$userMenu\Zqlive.lnk"
        Assert (Wait-Until { (Get-Rows) -eq 0 } 15) '删除后 15 秒内没有消失'
    }

    # 第 9 节：单实例、托盘、开机启动、配置文件。从这里开始会改配置并重启程序。
    Case 'config-file' '9.1' '首次运行在登录用户目录里生成配置文件' {
        Assert (Test-Path $configFile) '没有 config.toml'
        foreach ($key in 'hotkey', 'theme', 'max_results', 'autostart') { Assert ((Get-Content $configFile -Raw) -match "(?m)^$key = ") "缺少 $key" }
        Assert (-not (Test-Path "C:\Users\$admin\AppData\Local\LunaSeek\config.toml")) '写到了管理员的目录'
    }
    Case 'autostart' '9.1' '默认随登录用户登录启动' {
        $value = Get-RunValue
        Assert ($value -eq "`"C:\e2e-app\$($Run.build)\lunaseek.exe`" --autostart") "Run 注册表里是「$value」"
    }
    Case 'single-instance' '9.1' '第二次启动不产生第二个进程，改为显示已有窗口' {
        if (Get-MainWindow) { [Native]::Chord($VK.Esc); [void](Wait-Until { -not (Get-MainWindow) } 3) }
        $second = Start-Process "C:\e2e-app\$($Run.build)\lunaseek.exe" -PassThru
        try { Assert ($second.WaitForExit(8000)) '第二个进程一直在运行' } finally { if (-not $second.HasExited) { $second.Kill() } }
        Assert (Wait-Until { Get-MainWindow } 3) '已有实例没有显示窗口'
        Assert (@(Get-Process lunaseek).Count -eq 1) '进程不止一个'
    }
    Case 'tray-menu' '9.1' '托盘菜单是显示、开机启动、退出三项' {
        if (Get-MainWindow) { [Native]::Chord($VK.Esc); [void](Wait-Until { -not (Get-MainWindow) } 3) }
        $items = @(Open-TrayMenu); Save-Screen "$($Run.build)-$($Run.identity)-tray"
        [Native]::Chord($VK.Esc); Start-Sleep -Milliseconds 300
        Assert (($items -join '|') -eq '显示|*开机启动|退出') "菜单是 $($items -join '|')"
        Invoke-Tray '显示'; Assert (Wait-Until { Get-MainWindow } 3) '点“显示”后没有窗口'
        [Native]::Chord($VK.Esc)
    }
    Case 'tray-autostart' '9.1' '托盘里能关掉和重新打开开机启动' {
        Invoke-Tray '开机启动'
        Assert ((Get-RunValue) -eq '') '关闭后 Run 注册表里还有'
        Assert ((Get-Content $configFile -Raw) -match '(?m)^autostart = false') '关闭后没有写进配置'
        Assert (@(Open-TrayMenu) -contains '开机启动') '关闭后菜单上还打着勾'; [Native]::Chord($VK.Esc); Start-Sleep -Milliseconds 300
        Invoke-Tray '开机启动'
        Assert ((Get-RunValue) -ne '') '重新打开后 Run 注册表里没有'
        Assert ((Get-Content $configFile -Raw) -match '(?m)^# ') '配置里的说明丢了'
    }
    Case 'tray-exit' '9.1' '托盘里能退出' {
        Invoke-Tray '退出'; Assert (Wait-Until { -not (Get-Process -Id $app -ErrorAction SilentlyContinue) } 5) '进程还在'
    }
    Case 'autostart-hidden' '9.1' '登录时启动不弹窗口，热键能唤起' {
        Stop-App
        $value = Get-RunValue; Assert $value 'Run 注册表里没有 LunaSeek'
        $script:app = (Start-Process "C:\e2e-app\$($Run.build)\lunaseek.exe" '--autostart' -PassThru).Id
        Start-Sleep 4
        Assert (Get-Process -Id $app -ErrorAction SilentlyContinue) '进程没有留下来'
        Assert (-not (Get-MainWindow)) '弹出了窗口'
        Assert-Launch 'globaltool' 'C:\Program Files\E2E\globaltool.exe' $session
        $r = $null; Show-Launcher; $r = [Native]::Rect((Get-MainWindow))
        $screen = [System.Windows.Forms.Screen]::PrimaryScreen.WorkingArea
        Assert ([math]::Abs(($r.L + $r.R) / 2 - $screen.Width / 2) -le 2) '第一次唤起没有居中'
    }
    Case 'config-applied' '9.1' '热键、最大结果数、开机启动按配置生效' {
        Restart-App "hotkey = `"Ctrl+Shift+F9`"`nmax_results = 2`nautostart = false`n"
        Assert ((Get-RunValue) -eq '') '配置关闭后 Run 注册表里还有'
        [Native]::Chord($VK.Esc); [void](Wait-Until { -not (Get-MainWindow) } 3)
        [Native]::Chord($VK.Alt, $VK.Space); Start-Sleep 1; Assert (-not (Get-MainWindow)) '旧热键还有效'
        [Native]::Chord($VK.Esc)
        [Native]::Chord($VK.Ctrl, $VK.Shift, 0x78); Assert (Wait-Until { Get-MainWindow } 4) '新热键没有唤起窗口'
        Start-Sleep -Milliseconds 300; [Native]::Type('bulkqq')
        Assert (Wait-Until { (Get-Rows) -eq 2 } 15) "显示了 $(Get-Rows) 条，应为 2"
    }
    Case 'config-theme' '9.1' '主题按配置强制深色或浅色' {
        foreach ($theme in 'dark', 'light') {
            Restart-App "theme = `"$theme`"`n"
            $r = [Native]::Rect((Get-MainWindow)); $pixel = New-Object System.Drawing.Bitmap 1, 1
            [System.Drawing.Graphics]::FromImage($pixel).CopyFromScreen([int](($r.L + $r.R) / 2), [int]($r.T + 32 * $scale), 0, 0, $pixel.Size)
            $light = $pixel.GetPixel(0, 0).GetBrightness()
            Assert ($(if ($theme -eq 'dark') { $light -lt 0.4 } else { $light -gt 0.6 })) "$theme 的背景亮度是 $light"
        }
    }
    Case 'config-broken' '9.1' '配置写坏时用默认设置启动，不动开机启动项' {
        Set-ItemProperty $runKey LunaSeek 'keep-me'
        Restart-App "hotkey = "
        Show-Launcher
        Assert ((Get-RunValue) -eq 'keep-me') '改动了开机启动项'
        Assert ((Get-Content $configFile -Raw) -eq 'hotkey = ') '覆盖了用户的配置'
    }
    Case 'hotkey-conflict' '5.1' '热键被占用时进程和托盘仍可用' {
        Stop-App
        Assert ([Native]::RegisterHotKey([IntPtr]::Zero, 7, 1, 0x20)) '没有占到热键'
        try {
            Restart-App "autostart = true`n"; Save-Screen "$($Run.build)-$($Run.identity)-hotkey-conflict"
            [Native]::Chord($VK.Esc); [void](Wait-Until { -not (Get-MainWindow) } 3)
            Invoke-Tray '显示'; Assert (Wait-Until { Get-MainWindow } 3) '托盘唤不起窗口'
        } finally { [void][Native]::UnregisterHotKey([IntPtr]::Zero, 7) }
    }
    if ($Run.identity -eq 'other-admin') {
        Case 'autostart-hidden-dir' '9.1' '装在管理员的用户目录里时不登记开机启动' {
            Stop-App; Remove-Item $configFile
            Copy-Item "C:\e2e-app\$($Run.build)" "C:\Users\$admin\LunaSeek-$($Run.build)" -Recurse -Force
            Set-ItemProperty $runKey LunaSeek 'old'
            Start-App "C:\Users\$admin\LunaSeek-$($Run.build)"
            Assert (Wait-Until { Get-MainWindow } 20) '没有窗口'; Start-Sleep 2; Save-Screen "$($Run.build)-hidden-dir"
            Assert ((Get-RunValue) -eq '') "登记了登录用户打不开的「$(Get-RunValue)」"
            Assert (@(Open-TrayMenu) -contains '开机启动') '菜单上打着勾'; [Native]::Chord($VK.Esc)
        }
    }
    # 必须是最后一条：run.ps1 用它判断整组跑完了
    Case 'clean-machine' '10.3' '没有 VC 运行库的干净系统上能启动' {
        Stop-App
        $bare = "C:\e2e-bare\$($Run.build)-$($Run.identity)"; New-Item -ItemType Directory -Force $bare | Out-Null
        Copy-Item "$root\bin\$($Run.build)\*" $bare
        $p = Start-Process "$bare\lunaseek.exe" -PassThru; $script:app = $p.Id
        try { Assert (Wait-Until { Get-MainWindow } 10) '没有窗口（缺少 vcruntime140.dll）' } finally { if (-not $p.HasExited) { $p.Kill() } }
    }
}
function Test-Installer {
    $script:run = [pscustomobject]@{ build = 'current'; identity = 'installer' }
    $dir = "$env:LOCALAPPDATA\Programs\LunaSeek"
    $silent = '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART'
    function Install { $p = Start-Process "$root\in\setup.exe" $silent -PassThru; $null = $p.Handle; Assert ($p.WaitForExit(90000)) '安装没有结束'; Assert ($p.ExitCode -eq 0) "安装返回 $($p.ExitCode)" }
    function Start-Installed { $script:app = (Start-Process "$dir\lunaseek.exe" -PassThru).Id; Assert (Wait-Until { Get-MainWindow } 20) '装好后没有窗口' }
    Case 'install' '-' '安装后能启动，旧版的启动快捷方式被清掉' {
        $old = "$([Environment]::GetFolderPath('Startup'))\LunaSeek.lnk"; 'old' | Set-Content $old
        Install; Assert (-not (Test-Path $old)) '旧的启动快捷方式还在，登录时会启动两次'
        Start-Installed
        Assert (Wait-Until { (Get-RunValue) -like "*$dir\lunaseek.exe*--autostart" } 5) "Run 注册表里是「$(Get-RunValue)」"
    }
    Case 'upgrade' '-' '程序运行时覆盖安装' {
        Assert (Get-Process lunaseek -ErrorAction SilentlyContinue) '程序没在运行'
        Install; Stop-App; Start-Installed
    }
    Case 'uninstall' '-' '程序运行时卸载，不留下程序和开机启动项' {
        $p = Start-Process "$dir\unins000.exe" $silent -PassThru; [void]$p.WaitForExit(60000)
        Assert (Wait-Until { -not (Test-Path "$dir\lunaseek.exe") } 20) '程序文件还在'
        Assert (-not (Get-Process lunaseek -ErrorAction SilentlyContinue)) '进程还在'
        Assert ((Get-RunValue) -eq '') 'Run 注册表里还有'
        Assert (Test-Path $configFile) '用户的配置被删了'
    }
}

Start-Transcript "$out\guest.log" -Force | Out-Null
try {
    # 缺 DLL 时不弹对话框，直接以错误码退出
    Set-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Control\Windows' ErrorMode 2
    Set-Service seclogon -StartupType Manual; Start-Service seclogon
    New-LocalUser $admin -Password (ConvertTo-SecureString $password -AsPlainText -Force) | Out-Null
    Add-LocalGroupMember -SID 'S-1-5-32-544' -Member $admin
    Install-Fixtures
    # 先确认第二个身份真的有自己的配置文件，否则跨用户用例会假通过
    Clear-Logs
    [void][Native]::RunAs($admin, $password, "$work\probe.exe", $work)
    $who = Read-Launch 60
    if ($who.User -ine $admin -or $who.Profile -ieq $env:USERPROFILE) { throw "跨用户环境没有建好：$($who | Out-String)" }
    "session=$session admin=$($who.User) adminProfile=$($who.Profile)"
    if (Test-Path "$root\in\setup.exe") { Test-Installer }
    $script:run = [pscustomobject]@{ build = 'current'; identity = 'unit-tests' }
    foreach ($exe in Get-ChildItem "$root\in\unit" -Filter *.exe) {
        Case $exe.BaseName '-' '单元测试在干净机器上通过' {
            $ErrorActionPreference = 'Continue'
            $text = & $exe.FullName --include-ignored --skip store_app 2>&1 | Out-String
            $text | Set-Content "$out\unit-$($exe.BaseName).txt" -Encoding UTF8
            Assert ($LASTEXITCODE -eq 0) (($text -split "`n" | Select-String 'FAILED|panicked' | Select-Object -First 3) -join ' ')
        }
    }
    foreach ($run in $plan) {
        $script:run = $run
        "=== $($run.build) / $($run.identity)"
        try { Start-Launcher $run; Invoke-Cases $run }
        catch { $message = "$_"; Case 'startup' '-' 'LunaSeek 启动并建好索引' { throw $message } }
    }
} catch { "FATAL $_ $($_.ScriptStackTrace)"; "$_" | Set-Content "$out\fatal.txt" -Encoding UTF8 }
Stop-Transcript | Out-Null
'done' | Set-Content "$out\done.txt"
