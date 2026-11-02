param(
    [Parameter(Mandatory = $true)]
    [string] $Target,

    [Parameter(Mandatory = $true)]
    [string] $ZipArchive,

    [Parameter(Mandatory = $true)]
    [string] $Version,

    [Parameter(Mandatory = $true)]
    [string] $SetupExe
)

$ErrorActionPreference = "Stop"

$Version = $Version -replace '^v', ''
$sourceDir = Join-Path $PWD "target/$Target/release"
$exe = Join-Path $sourceDir "lunaseek.exe"
if (-not (Test-Path $exe)) {
    throw "Release binary not found: $exe"
}

New-Item -ItemType Directory -Force -Path dist | Out-Null
Copy-Item $exe (Join-Path dist "lunaseek.exe")
Compress-Archive -Path (Join-Path dist "lunaseek.exe") -DestinationPath $ZipArchive -Force

$iss = Join-Path $PWD ".github/scripts/lunaseek.iss"
$setupBaseName = [System.IO.Path]::GetFileNameWithoutExtension($SetupExe)

$isccCmd = Get-Command iscc -ErrorAction SilentlyContinue
if ($isccCmd) {
    $iscc = $isccCmd.Source
} else {
    $isccCandidates = @(
        "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
        "${env:ProgramFiles}\Inno Setup 6\ISCC.exe"
    )
    $iscc = $isccCandidates | Where-Object { Test-Path $_ } | Select-Object -First 1
}
if (-not $iscc) {
    throw "Inno Setup 6 ISCC.exe not found. Install from https://jrsoftware.org/isinfo.php"
}

& $iscc $iss `
    "/DMyAppVersion=$Version" `
    "/DMySourceDir=$sourceDir" `
    "/DOutputDir=$PWD" `
    "/DOutputBaseFilename=$setupBaseName"

if (-not (Test-Path $SetupExe)) {
    throw "Setup executable was not created: $SetupExe"
}

Write-Host "Created $ZipArchive and $SetupExe"
