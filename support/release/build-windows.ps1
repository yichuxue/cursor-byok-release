# Builds the Windows NSH release bundle for the version declared in
# apps/desktop/nsh.json. Signing stays separate; this script never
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

$CargoToml = Get-Content (Join-Path $Desktop "Cargo.toml") -Raw
if ($CargoToml -notmatch '(?m)^name\s*=\s*"nsh-app-cursor-byok"\s*$') {
    throw "apps\desktop\Cargo.toml must declare package name nsh-app-cursor-byok"
}
if ($CargoToml -notmatch ('(?m)^version\s*=\s*"' + [regex]::Escape($Version) + '"\s*$')) {
    throw "apps\desktop\Cargo.toml version must match apps\desktop\nsh.json ($Version)"
}

$Icon = Join-Path $Desktop "assets\icon.png"
if (-not (Test-Path -LiteralPath $Icon)) { throw "missing application icon: $Icon" }

$OutDir = Join-Path $Root "target\release\bundle\windows"
if (Test-Path -LiteralPath $OutDir) { Remove-Item -Recurse -Force -LiteralPath $OutDir }
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

Push-Location $Desktop
try {
    & nsh package --target windows --icon "assets\icon.png" --out $OutDir
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}
finally {
    Pop-Location
}

$ProductName = [string]$NshManifest.name
$BundleDir = Join-Path $OutDir $ProductName
if (-not (Test-Path -LiteralPath $BundleDir -PathType Container)) {
    throw "missing packaged Windows app directory: $BundleDir"
}

$Packaged = Get-ChildItem -Path $BundleDir -Filter "*.exe" |
    Where-Object { $_.Name -notlike "*-setup.exe" } |
    Select-Object -First 1
if (-not $Packaged) { throw "missing packaged Windows executable under $BundleDir" }

$AppSourceDir = $BundleDir
$StageAppDir = Join-Path $Root "target\release\windows-app"
if (Test-Path -LiteralPath $StageAppDir) { Remove-Item -Recurse -Force -LiteralPath $StageAppDir }
New-Item -ItemType Directory -Force -Path $StageAppDir | Out-Null
Copy-Item -Recurse -Force -Path (Join-Path $AppSourceDir "*") -Destination $StageAppDir

$Exe = Join-Path $StageAppDir "cursor-byok-desktop.exe"
$CopiedExe = Join-Path $StageAppDir $Packaged.Name
if ($CopiedExe -ne $Exe) {
    Move-Item -Force -LiteralPath $CopiedExe -Destination $Exe
}
if (-not (Test-Path -LiteralPath (Join-Path $StageAppDir "nsh"))) {
    throw "missing packaged NSH runtime bundle directory under $StageAppDir"
}

$file = Get-Item -LiteralPath $Exe
$hash = (Get-FileHash -LiteralPath $Exe -Algorithm SHA256).Hash
"{0}`n  {1:N1} MB  {2}`n  {3}" -f $file.FullName, ($file.Length / 1MB), $file.LastWriteTime, $hash
