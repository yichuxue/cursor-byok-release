# Builds the Windows release executable for the version declared in
# apps/desktop/Cargo.toml. Signing stays on the Mac; this script never
# reads the updater key. See RELEASING.md, "每次发布" step 3.
#
#   powershell -NoProfile -ExecutionPolicy Bypass -File support\release\build-windows.ps1

$ErrorActionPreference = "Stop"
$Root = Resolve-Path (Join-Path $PSScriptRoot "..\..")
$CargoToml = Get-Content (Join-Path $Root "apps\desktop\Cargo.toml") -Raw
if ($CargoToml -notmatch '(?m)^version\s*=\s*"([^"]+)"') {
    throw "could not read version from apps\desktop\Cargo.toml"
}
$Version = $Matches[1]
if ($Version -notmatch '^\d+\.\d+\.\d+$') {
    throw "desktop version must be stable SemVer, got '$Version'"
}

Push-Location $Root
try {
    & cargo build --release --locked --package cursor-byok-desktop
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}
finally {
    Pop-Location
}

$Exe = Join-Path $Root "target\release\cursor-byok-desktop.exe"
if (-not (Test-Path -LiteralPath $Exe)) { throw "missing build output: $Exe" }
$file = Get-Item -LiteralPath $Exe
$hash = (Get-FileHash -LiteralPath $Exe -Algorithm SHA256).Hash
"{0}`n  {1:N1} MB  {2}`n  {3}" -f $file.FullName, ($file.Length / 1MB), $file.LastWriteTime, $hash
