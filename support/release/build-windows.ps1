# Builds the Windows NSH release executable for the version declared in
# apps/desktop/nsh.json. Signing stays on the Mac; this script never
# reads the updater key.
#
#   powershell -NoProfile -ExecutionPolicy Bypass -File support\release\build-windows.ps1

$ErrorActionPreference = "Stop"
$Root = Resolve-Path (Join-Path $PSScriptRoot "..\..")
$Desktop = Join-Path $Root "apps\desktop"
$NshManifest = Get-Content (Join-Path $Desktop "nsh.json") -Raw | ConvertFrom-Json
$Version = [string]$NshManifest.version
if ($Version -notmatch '^\d+\.\d+\.\d+$') {
    throw "desktop version in apps\desktop\nsh.json must be stable SemVer, got '$Version'"
}

$Ico = Join-Path $Desktop "icons\icon.ico"
if (-not (Test-Path -LiteralPath $Ico)) { throw "missing application icon: $Ico" }

$OutDir = Join-Path $Root "target\release\bundle\windows"
if (Test-Path -LiteralPath $OutDir) { Remove-Item -Recurse -Force -LiteralPath $OutDir }
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

Push-Location $Desktop
try {
    & nsh package --target windows --arch x64 --icon "icons\icon.ico" --out $OutDir
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}
finally {
    Pop-Location
}

$Packaged = Get-ChildItem -Path $OutDir -Filter "*.exe" -Recurse | Select-Object -First 1
if (-not $Packaged) { throw "missing packaged Windows executable under $OutDir" }

$Exe = Join-Path $Root "target\release\cursor-byok-desktop.exe"
New-Item -ItemType Directory -Force -Path (Split-Path -Parent $Exe) | Out-Null
Copy-Item -Force -LiteralPath $Packaged.FullName -Destination $Exe

$file = Get-Item -LiteralPath $Exe
$hash = (Get-FileHash -LiteralPath $Exe -Algorithm SHA256).Hash
"{0}`n  {1:N1} MB  {2}`n  {3}" -f $file.FullName, ($file.Length / 1MB), $file.LastWriteTime, $hash
