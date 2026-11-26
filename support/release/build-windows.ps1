# Builds the Windows release exe and NSIS installer for the version already
# in apps/desktop/package.json. Signing stays on the Mac; this script never
# reads the updater key. See RELEASING.md, "每次发布" step 3.
#
#   powershell -NoProfile -ExecutionPolicy Bypass -File support\release\build-windows.ps1

$ErrorActionPreference = "Stop"
$Root = Resolve-Path (Join-Path $PSScriptRoot "..\..")
$Desktop = Join-Path $Root "apps\desktop"
$Version = (Get-Content (Join-Path $Desktop "package.json") -Raw | ConvertFrom-Json).version
if ($Version -notmatch '^\d+\.\d+\.\d+$') {
    throw "desktop version must be stable SemVer, got '$Version'"
}

$Bundle = Join-Path $Root "target\release\bundle\nsis"
if (Test-Path -LiteralPath $Bundle) {
    Get-ChildItem -LiteralPath $Bundle -File | Remove-Item -LiteralPath { $_.FullName } -Force
}

Push-Location $Desktop
try {
    & npm run tauri -- build --bundles nsis --config ../../support/release/windows-build.json
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}
finally {
    Pop-Location
}

$Exe = Join-Path $Root "target\release\cursor-byok-desktop.exe"
$Setup = Join-Path $Bundle "Cursor BYOK_${Version}_x64-setup.exe"
foreach ($path in @($Exe, $Setup)) {
    if (-not (Test-Path -LiteralPath $path)) { throw "missing build output: $path" }
    $file = Get-Item -LiteralPath $path
    $hash = (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash
    "{0}`n  {1:N1} MB  {2}`n  {3}" -f $file.FullName, ($file.Length / 1MB), $file.LastWriteTime, $hash
}
