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

$Ico = Join-Path $Root "apps\desktop\icons\icon.ico"
if (-not (Test-Path -LiteralPath $Ico)) { throw "missing application icon: $Ico" }

# Stamp RT_ICON (3) and RT_GROUP_ICON (14) into the linked PE while keeping
# gpui's existing RT_MANIFEST (24) intact (avoids MSVC LNK1241 from dual .res).
Add-Type -TypeDefinition @"
using System;
using System.IO;
using System.Runtime.InteropServices;

public static class PeIconResource {
    private const int RT_ICON = 3;
    private const int RT_GROUP_ICON = 14;
    private const ushort LANG_EN_US = 0x0409;

    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    private static extern IntPtr BeginUpdateResourceW(string pFileName, bool bDeleteExistingResources);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool UpdateResourceW(
        IntPtr hUpdate, IntPtr lpType, IntPtr lpName, ushort wLanguage, byte[] lpData, uint cbData);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool EndUpdateResourceW(IntPtr hUpdate, bool fDiscard);

    public static void Embed(string exePath, string icoPath) {
        byte[] ico = File.ReadAllBytes(icoPath);
        if (ico.Length < 6 || BitConverter.ToUInt16(ico, 0) != 0 || BitConverter.ToUInt16(ico, 2) != 1) {
            throw new InvalidDataException("Invalid ICO header: " + icoPath);
        }
        ushort count = BitConverter.ToUInt16(ico, 4);
        if (count == 0 || ico.Length < 6 + count * 16) {
            throw new InvalidDataException("Truncated ICO directory: " + icoPath);
        }

        IntPtr hUpdate = BeginUpdateResourceW(exePath, false);
        if (hUpdate == IntPtr.Zero) {
            throw new InvalidOperationException("BeginUpdateResourceW failed: " + Marshal.GetLastWin32Error());
        }

        bool committed = false;
        try {
            using (MemoryStream grp = new MemoryStream(6 + count * 14))
            using (BinaryWriter bw = new BinaryWriter(grp)) {
                bw.Write((ushort)0);
                bw.Write((ushort)1);
                bw.Write(count);

                for (ushort i = 0; i < count; i++) {
                    int entryOffset = 6 + i * 16;
                    uint bytesInRes = BitConverter.ToUInt32(ico, entryOffset + 8);
                    uint imageOffset = BitConverter.ToUInt32(ico, entryOffset + 12);
                    if ((ulong)imageOffset + bytesInRes > (ulong)ico.Length) {
                        throw new InvalidDataException("ICO frame out of bounds");
                    }

                    ushort iconId = (ushort)(i + 1);
                    byte[] frame = new byte[bytesInRes];
                    Buffer.BlockCopy(ico, (int)imageOffset, frame, 0, (int)bytesInRes);
                    if (!UpdateResourceW(hUpdate, (IntPtr)RT_ICON, (IntPtr)iconId, LANG_EN_US, frame, bytesInRes)) {
                        throw new InvalidOperationException("UpdateResourceW(RT_ICON) failed: " + Marshal.GetLastWin32Error());
                    }

                    bw.Write(ico, entryOffset, 12);
                    bw.Write(iconId);
                }

                bw.Flush();
                byte[] grpBytes = grp.ToArray();
                if (!UpdateResourceW(hUpdate, (IntPtr)RT_GROUP_ICON, (IntPtr)1, LANG_EN_US, grpBytes, (uint)grpBytes.Length)) {
                    throw new InvalidOperationException("UpdateResourceW(RT_GROUP_ICON) failed: " + Marshal.GetLastWin32Error());
                }
            }

            if (!EndUpdateResourceW(hUpdate, false)) {
                throw new InvalidOperationException("EndUpdateResourceW failed: " + Marshal.GetLastWin32Error());
            }
            committed = true;
        }
        finally {
            if (!committed) {
                EndUpdateResourceW(hUpdate, true);
            }
        }
    }
}
"@

[PeIconResource]::Embed($Exe, $Ico)

$file = Get-Item -LiteralPath $Exe
$hash = (Get-FileHash -LiteralPath $Exe -Algorithm SHA256).Hash
"{0}`n  {1:N1} MB  {2}`n  {3}" -f $file.FullName, ($file.Length / 1MB), $file.LastWriteTime, $hash
