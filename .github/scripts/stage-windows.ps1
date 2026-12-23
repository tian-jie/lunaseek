<#
.SYNOPSIS
把 lunaseek.exe 和它依赖的 VC 运行库放进同一个目录。安装包、便携 zip 和沙箱测试都用这份目录。

.DESCRIPTION
干净的 Windows 没有 VC 运行库。Skia 的预编译库只提供动态运行库版本，所以不能静态链接，
改为按微软允许的方式把运行库 DLL 放在程序旁边。
#>
param(
    [Parameter(Mandatory = $true)] [string] $Exe,
    [Parameter(Mandatory = $true)] [string] $Destination,
    [string] $Target = 'x86_64-pc-windows-msvc'
)
$ErrorActionPreference = 'Stop'

$arch = if ($Target -like 'aarch64*') { 'arm64' } else { 'x64' }
$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
if (-not (Test-Path $vswhere)) { throw 'vswhere.exe not found. Install Visual Studio Build Tools.' }
$runtime = & $vswhere -products * -find "VC\Redist\MSVC\*\$arch\Microsoft.VC*.CRT\vcruntime140.dll" |
    Sort-Object { [version](Get-Item $_).VersionInfo.FileVersionRaw } |
    Select-Object -Last 1 | Split-Path
if (-not $runtime) { throw "VC runtime redistributable for $arch not found in Visual Studio." }

New-Item -ItemType Directory -Force $Destination | Out-Null
Copy-Item $Exe (Join-Path $Destination 'lunaseek.exe') -Force
foreach ($dll in 'vcruntime140.dll', 'vcruntime140_1.dll', 'msvcp140.dll') {
    Copy-Item (Join-Path $runtime $dll) $Destination -Force
}
Write-Host "Staged lunaseek.exe with VC runtime from $runtime"
