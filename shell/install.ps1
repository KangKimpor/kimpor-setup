<#
.SYNOPSIS
    Installs Kimpor Shell binaries into versioned directories and optionally switches the current
    user's Windows shell to kimpor-guard.exe, with full transactional rollback and safe -Restore.

.DESCRIPTION
    Default (no switches): validates and stages binaries into a new versioned directory under
    %LOCALAPPDATA%\KimporsDock\bin\versions\<version>, creates Start Menu shortcuts, and writes
    RECOVERY.txt without touching Winlogon or folder handlers.

    -ReplaceShell: validates that all four executables are real runnable Windows PE binaries,
    stages a complete versioned install before switching any registry value, preserves all
    existing sibling registry values (never recreates existing keys), backs up every modified
    value with exact existence and type, registers reversible Folder/Directory/Drive open verbs
    and DelegateExecute overrides, and sets HKCU Winlogon\Shell to the staged kimpor-guard.exe.
    Automatically rolls back all registry changes and deletes the failed staging folder on error.

    -Restore: reverses ONLY values and shortcuts still owned by Kimpor, restoring original backed-up
    values (with original registry types) or removing values that did not exist prior to install.
#>
[CmdletBinding()]
param(
    [switch]$ReplaceShell,
    [switch]$Restore,
    [string]$SourceDir,
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA 'KimporsDock\bin'),
    [string]$ConfigDir,
    [string]$StartMenuDir,
    # Test-only override: prefixes all HKCU registry paths under e.g. Software\KimporTest\...
    [string]$RegistryRoot = ''
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

if ($ReplaceShell -and $Restore) {
    Write-Error 'Cannot specify both -ReplaceShell and -Restore at the same time.'
    exit 1
}

$RequiredBins = @(
    'kimpor-guard.exe',
    'kimpor-shell.exe',
    'kimpors-dock.exe'
)

$InstallDir = [System.IO.Path]::GetFullPath($InstallDir)
if (-not $ConfigDir) {
    $ConfigDir = if ($env:KIMPOR_CONFIG_DIR) { $env:KIMPOR_CONFIG_DIR } else { Join-Path $env:APPDATA 'KimporsDock' }
}
$ConfigDir = [System.IO.Path]::GetFullPath($ConfigDir)
if (-not $StartMenuDir) {
    $StartMenuDir = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\Kimpor'
}
$StartMenuDir = [System.IO.Path]::GetFullPath($StartMenuDir)

$RegPrefix = $RegistryRoot.Trim('\')
function Join-RegSubKey {
    param([string]$SubKey)
    if ($RegPrefix) { return "$RegPrefix\$SubKey" }
    return $SubKey
}

$WinlogonSubKey = Join-RegSubKey 'Software\Microsoft\Windows NT\CurrentVersion\Winlogon'
$FolderCmdSubKey = Join-RegSubKey 'Software\Classes\Folder\shell\open\command'
$DirShellSubKey = Join-RegSubKey 'Software\Classes\Directory\shell'
$DirCmdSubKey = Join-RegSubKey 'Software\Classes\Directory\shell\open\command'
$DriveShellSubKey = Join-RegSubKey 'Software\Classes\Drive\shell'
$DriveCmdSubKey = Join-RegSubKey 'Software\Classes\Drive\shell\open\command'

# Win+E. Written by the "Use Kimpor Explorer" switch, not by this script, but -Restore undoes it.
$WinECmdSubKey = Join-RegSubKey 'Software\Classes\CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}\shell\opennewwindow\command'
# Where that switch keeps what it replaced, one value per replaced value, named `key|value`.
$SwitchBackupSubKey = Join-RegSubKey 'Software\KimporsDock\FileManagerBackup'

$StateFile = Join-Path $ConfigDir 'install-state.json'
$RecoveryFile = Join-Path $InstallDir 'RECOVERY.txt'

function Resolve-SourceDirectory {
    param([string]$Explicit)
    if ($Explicit) {
        return [System.IO.Path]::GetFullPath($Explicit)
    }
    $candidates = @(
        $PSScriptRoot,
        (Join-Path $PSScriptRoot '..\target\release'),
        (Join-Path $PSScriptRoot '..\dist')
    )
    foreach ($dir in $candidates) {
        if ((Test-Path -LiteralPath (Join-Path $dir 'kimpor-guard.exe') -PathType Leaf) -and
            (Test-Path -LiteralPath (Join-Path $dir 'kimpor-shell.exe') -PathType Leaf)) {
            return [System.IO.Path]::GetFullPath($dir)
        }
    }
    return [System.IO.Path]::GetFullPath($PSScriptRoot)
}

function Test-ValidWindowsPeExe {
    param([string]$Path)
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        return $false
    }
    try {
        $info = Get-Item -LiteralPath $Path
        $fileLen = [int64]$info.Length
        # Any real runnable Windows PE executable has DOS + PE headers + section table + code section.
        if ($fileLen -lt 1024) {
            return $false
        }
        $stream = [System.IO.File]::OpenRead($Path)
        try {
            $dos = New-Object byte[] 64
            if ($stream.Read($dos, 0, 64) -ne 64) { return $false }
            if ($dos[0] -ne 0x4D -or $dos[1] -ne 0x5A) { return $false } # 'MZ'
            $peOffset = [int64][BitConverter]::ToUInt32($dos, 0x3C)
            if ($peOffset -lt 64 -or ($peOffset + 24) -gt $fileLen) { return $false }

            [void]$stream.Seek($peOffset, [System.IO.SeekOrigin]::Begin)
            $peAndCoff = New-Object byte[] 24
            if ($stream.Read($peAndCoff, 0, 24) -ne 24) { return $false }
            # 'PE\0\0'
            if ($peAndCoff[0] -ne 0x50 -or $peAndCoff[1] -ne 0x45 -or $peAndCoff[2] -ne 0x00 -or $peAndCoff[3] -ne 0x00) {
                return $false
            }
            $machine = [BitConverter]::ToUInt16($peAndCoff, 4)
            # AMD64 (0x8664), ARM64 (0xAA64), I386 (0x014C)
            if ($machine -notin @(0x8664, 0xAA64, 0x014C)) { return $false }

            $numSections = [int][BitConverter]::ToUInt16($peAndCoff, 6)
            $sizeOfOptHeader = [int][BitConverter]::ToUInt16($peAndCoff, 20)
            $characteristics = [BitConverter]::ToUInt16($peAndCoff, 22)
            # Must have at least 1 section, a real optional header, EXECUTABLE_IMAGE (0x0002), and NOT DLL (0x2000).
            if ($numSections -lt 1 -or $numSections -gt 128) { return $false }
            if ($sizeOfOptHeader -lt 96) { return $false }
            if (($characteristics -band 0x0002) -eq 0) { return $false }
            if (($characteristics -band 0x2000) -ne 0) { return $false }

            $optOffset = $peOffset + 24
            $secTableOffset = $optOffset + $sizeOfOptHeader
            $secTableBytes = [int64]$numSections * 40
            if (($secTableOffset + $secTableBytes) -gt $fileLen) { return $false }

            $opt = New-Object byte[] $sizeOfOptHeader
            if ($stream.Read($opt, 0, $sizeOfOptHeader) -ne $sizeOfOptHeader) { return $false }
            $optMagic = [BitConverter]::ToUInt16($opt, 0)
            # PE32 (0x10B) or PE32+ (0x20B)
            if ($optMagic -notin @(0x010B, 0x020B)) { return $false }
            if ($optMagic -eq 0x020B -and $sizeOfOptHeader -lt 112) { return $false }

            $entryPointRva = [uint64][BitConverter]::ToUInt32($opt, 16)
            $sizeOfImage = [uint64][BitConverter]::ToUInt32($opt, 56)
            $sizeOfHeaders = [uint64][BitConverter]::ToUInt32($opt, 60)
            $subsystem = [BitConverter]::ToUInt16($opt, 68)
            if ($entryPointRva -eq 0) { return $false }
            if ($sizeOfHeaders -eq 0 -or $sizeOfImage -le $sizeOfHeaders) { return $false }
            # IMAGE_SUBSYSTEM_WINDOWS_GUI (2) or IMAGE_SUBSYSTEM_WINDOWS_CUI (3)
            if ($subsystem -notin @(2, 3)) { return $false }

            $secBuf = New-Object byte[] ($numSections * 40)
            if ($stream.Read($secBuf, 0, $secBuf.Length) -ne $secBuf.Length) { return $false }

            $hasUsableExecSection = $false
            $entryPointInExecSection = $false
            $entryFileOffset = [int64]-1
            for ($i = 0; $i -lt $numSections; $i++) {
                $b = $i * 40
                $virtSize = [uint64][BitConverter]::ToUInt32($secBuf, $b + 8)
                $virtAddr = [uint64][BitConverter]::ToUInt32($secBuf, $b + 12)
                $sizeRaw = [uint64][BitConverter]::ToUInt32($secBuf, $b + 16)
                $ptrRaw = [uint64][BitConverter]::ToUInt32($secBuf, $b + 20)
                $secChars = [uint32][BitConverter]::ToUInt32($secBuf, $b + 36)

                if ($sizeRaw -gt 0) {
                    if ($ptrRaw -lt $sizeOfHeaders) { return $false }
                    if (([int64]$ptrRaw + [int64]$sizeRaw) -gt $fileLen) { return $false }
                }

                # Executable code section (IMAGE_SCN_MEM_EXECUTE = 0x20000000) with real raw bytes.
                if ((($secChars -band 0x20000000) -ne 0) -and $sizeRaw -gt 0) {
                    $hasUsableExecSection = $true
                    $span = if ($virtSize -gt $sizeRaw) { $virtSize } else { $sizeRaw }
                    if ($entryPointRva -ge $virtAddr -and $entryPointRva -lt ($virtAddr + $span)) {
                        $delta = $entryPointRva - $virtAddr
                        if ($delta -lt $sizeRaw) {
                            $entryPointInExecSection = $true
                            $entryFileOffset = [int64]($ptrRaw + $delta)
                        }
                    }
                }
            }

            if (-not $hasUsableExecSection -or -not $entryPointInExecSection -or $entryFileOffset -lt 0) {
                return $false
            }
            # Confirm the entry point actually contains non-zero machine code bytes (rejects zero-filled fakes).
            $epSampleLen = [int][Math]::Min(16, $fileLen - $entryFileOffset)
            if ($epSampleLen -lt 4) { return $false }
            [void]$stream.Seek($entryFileOffset, [System.IO.SeekOrigin]::Begin)
            $epBytes = New-Object byte[] $epSampleLen
            if ($stream.Read($epBytes, 0, $epSampleLen) -ne $epSampleLen) { return $false }
            $anyNonZero = $false
            foreach ($bt in $epBytes) {
                if ($bt -ne 0) { $anyNonZero = $true; break }
            }
            if (-not $anyNonZero) { return $false }

            return $true
        } finally {
            $stream.Dispose()
        }
    } catch {
        return $false
    }
}

function Test-StagedProgramSelfTest {
    param(
        [string]$ExePath,
        [int]$TimeoutMs = 15000
    )
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $ExePath
    $psi.Arguments = '--self-test'
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $proc = New-Object System.Diagnostics.Process
    $proc.StartInfo = $psi
    try {
        if (-not $proc.Start()) {
            return $false
        }
        if (-not $proc.WaitForExit($TimeoutMs)) {
            try { $proc.Kill() } catch {}
            return $false
        }
        return ($proc.ExitCode -eq 0)
    } catch {
        return $false
    } finally {
        $proc.Dispose()
    }
}

function Write-FileAtomicUtf8 {
    param(
        [string]$Path,
        [string]$Content
    )
    $dir = Split-Path -Parent $Path
    if (-not (Test-Path -LiteralPath $dir -PathType Container)) {
        New-Item -ItemType Directory -Path $dir -Force | Out-Null
    }
    $suffix = "{0}.{1}" -f $PID, ([Guid]::NewGuid().ToString('N').Substring(0, 6))
    $tmp = "{0}.tmp.{1}" -f $Path, $suffix
    $bak = "{0}.bak.{1}" -f $Path, $suffix
    try {
        $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
        [System.IO.File]::WriteAllText($tmp, $Content, $utf8NoBom)
        if (Test-Path -LiteralPath $Path -PathType Leaf) {
            [System.IO.File]::Replace($tmp, $Path, $bak)
            if (Test-Path -LiteralPath $bak -PathType Leaf) {
                try { Remove-Item -LiteralPath $bak -Force } catch {}
            }
        } else {
            [System.IO.File]::Move($tmp, $Path)
        }
    } catch {
        if (Test-Path -LiteralPath $tmp -PathType Leaf) {
            try { Remove-Item -LiteralPath $tmp -Force } catch {}
        }
        if (Test-Path -LiteralPath $bak -PathType Leaf) {
            try { Remove-Item -LiteralPath $bak -Force } catch {}
        }
        throw
    }
}

# Safe HKCU registry helpers using .NET RegistryKey (NEVER recreates/wipes existing keys).
function Read-HkcuValueSnapshot {
    param(
        [string]$SubKey,
        [string]$ValueName
    )
    $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey($SubKey, $false)
    if ($null -eq $key) {
        return [ordered]@{
            SubKey    = $SubKey
            ValueName = $ValueName
            Existed   = $false
            Kind      = 'String'
            Value     = $null
        }
    }
    try {
        $raw = $key.GetValue($ValueName, $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
        if ($null -eq $raw) {
            return [ordered]@{
                SubKey    = $SubKey
                ValueName = $ValueName
                Existed   = $false
                Kind      = 'String'
                Value     = $null
            }
        }
        $kind = $key.GetValueKind($ValueName).ToString()
        $val = $raw
        if ($kind -eq 'Binary' -and $raw -is [byte[]]) {
            $val = [Convert]::ToBase64String($raw)
        }
        return [ordered]@{
            SubKey    = $SubKey
            ValueName = $ValueName
            Existed   = $true
            Kind      = $kind
            Value     = $val
        }
    } finally {
        $key.Dispose()
    }
}

function Write-HkcuValue {
    param(
        [string]$SubKey,
        [string]$ValueName,
        [object]$Value,
        [string]$Kind = 'String'
    )
    # CreateSubKey opens existing keys untouched and creates only missing segments.
    $key = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey($SubKey)
    if ($null -eq $key) {
        throw "Failed to open or create HKCU\$SubKey"
    }
    try {
        $regKind = [Microsoft.Win32.RegistryValueKind]::$Kind
        $toWrite = $Value
        if ($Kind -eq 'Binary' -and $Value -is [string]) {
            $toWrite = [Convert]::FromBase64String($Value)
        }
        $key.SetValue($ValueName, $toWrite, $regKind)
    } finally {
        $key.Dispose()
    }
}

function Remove-HkcuValue {
    param(
        [string]$SubKey,
        [string]$ValueName
    )
    $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey($SubKey, $true)
    if ($null -eq $key) { return }
    try {
        if ($null -ne $key.GetValue($ValueName, $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)) {
            $key.DeleteValue($ValueName, $false)
        }
    } finally {
        $key.Dispose()
    }
}

function Restore-HkcuSnapshot {
    param([object]$Snapshot)
    if ($Snapshot.Existed) {
        Write-HkcuValue -SubKey $Snapshot.SubKey -ValueName $Snapshot.ValueName -Value $Snapshot.Value -Kind $Snapshot.Kind
    } else {
        Remove-HkcuValue -SubKey $Snapshot.SubKey -ValueName $Snapshot.ValueName
    }
}

# What a handler value was before the file manager switch replaced it (absent if it did not exist).
function Read-SwitchBackup {
    param(
        [string]$SubKey,
        [string]$ValueName
    )
    $plain = if ($RegPrefix) { $SubKey.Substring($RegPrefix.Length + 1) } else { $SubKey }
    $snap = Read-HkcuValueSnapshot -SubKey $SwitchBackupSubKey -ValueName "$plain|$ValueName"
    $snap.SubKey = $SubKey
    $snap.ValueName = $ValueName
    return $snap
}

function Test-KimporCommand {
    param([string]$SubKey)
    $snap = Read-HkcuValueSnapshot -SubKey $SubKey -ValueName ''
    return ($snap.Existed -and ($snap.Value -as [string]) -match 'kimpors-dock\.exe" --explorer')
}

# Gives Win+E back to Windows if the switch pointed it at Kimpor's Explorer.
function Restore-WinE {
    if (-not (Test-KimporCommand $WinECmdSubKey)) { return }
    foreach ($name in '', 'DelegateExecute') {
        Restore-HkcuSnapshot -Snapshot (Read-SwitchBackup -SubKey $WinECmdSubKey -ValueName $name)
    }
    Write-Host '  Gave Win+E back to Windows'
}

function New-ShortcutFile {
    param(
        [string]$ShortcutPath,
        [string]$TargetPath,
        [string]$Arguments = '',
        [string]$Description = '',
        [string]$Icon
    )
    $wsh = New-Object -ComObject WScript.Shell
    $lnk = $wsh.CreateShortcut($ShortcutPath)
    $lnk.TargetPath = $TargetPath
    if ($Arguments) { $lnk.Arguments = $Arguments }
    if ($Icon) { $lnk.IconLocation = $Icon }
    if ($Description) { $lnk.Description = $Description }
    $lnk.WorkingDirectory = Split-Path -Parent $TargetPath
    $lnk.Save()
}

function Install-ShortcutsTransactional {
    param([string]$BinDir)
    $dirExisted = Test-Path -LiteralPath $StartMenuDir -PathType Container
    if (-not $dirExisted) {
        New-Item -ItemType Directory -Path $StartMenuDir -Force | Out-Null
    }

    $targets = @()
    $shellExe = Join-Path $BinDir 'kimpor-shell.exe'
    $guardExe = Join-Path $BinDir 'kimpor-guard.exe'
    $explorerExe = Join-Path $BinDir 'kimpors-dock.exe'

    if (Test-Path -LiteralPath $explorerExe -PathType Leaf) {
        $targets += @{
            Path = (Join-Path $StartMenuDir 'Kimpor Explorer.lnk')
            Target = $explorerExe
            Args = '--explorer'
            Icon = "$explorerExe,1"
            Desc = 'Kimpor File Explorer'
        }
    }
    if (Test-Path -LiteralPath $shellExe -PathType Leaf) {
        $targets += @{
            Path = (Join-Path $StartMenuDir 'Kimpor Shell (Preview).lnk')
            Target = $shellExe
            Args = '--preview'
            Desc = 'Preview Kimpor Desktop and Taskbar beside Explorer'
        }
    }
    if (Test-Path -LiteralPath $guardExe -PathType Leaf) {
        $targets += @{
            Path = (Join-Path $StartMenuDir 'Restore Windows Explorer.lnk')
            Target = $guardExe
            Args = '--restore'
            Desc = 'Restore Windows Explorer as your desktop shell'
        }
    }

    $backups = @()
    $created = @()
    foreach ($t in $targets) {
        $existed = Test-Path -LiteralPath $t.Path -PathType Leaf
        $origBytes = if ($existed) { [System.IO.File]::ReadAllBytes($t.Path) } else { $null }
        $backups += @{
            Path = $t.Path
            Existed = $existed
            Bytes = $origBytes
        }
        New-ShortcutFile -ShortcutPath $t.Path -TargetPath $t.Target -Arguments $t.Args -Description $t.Desc -Icon $t['Icon']
        $created += $t.Path
    }

    return [ordered]@{
        DirExisted = $dirExisted
        Created    = @($created)
        Backups    = @($backups)
    }
}

function Restore-ShortcutTransaction {
    param([object]$Tx)
    $errors = @()
    if ($null -eq $Tx) { return $errors }
    foreach ($b in $Tx.Backups) {
        try {
            if ($b.Existed -and $null -ne $b.Bytes) {
                [System.IO.File]::WriteAllBytes($b.Path, $b.Bytes)
            } elseif (Test-Path -LiteralPath $b.Path -PathType Leaf) {
                Remove-Item -LiteralPath $b.Path -Force
            }
        } catch {
            $errors += "shortcut '$($b.Path)': $($_.Exception.Message)"
        }
    }
    if (-not $Tx.DirExisted -and (Test-Path -LiteralPath $StartMenuDir -PathType Container)) {
        try {
            $rem = @(Get-ChildItem -LiteralPath $StartMenuDir -Force)
            if ($rem.Count -eq 0) {
                Remove-Item -LiteralPath $StartMenuDir -Force
            }
        } catch {
            $errors += "shortcut dir '$StartMenuDir': $($_.Exception.Message)"
        }
    }
    return $errors
}

function Write-RecoveryInstructions {
    $recoveryText = @"
Kimpor Shell Emergency Recovery (works even without kimpor-guard.exe)
=====================================================================

1. At Windows sign-in: hold Shift while signing in.

2. If you are on a blank screen or kimpor-guard.exe is missing/broken:
   a) Press Ctrl+Shift+Esc to open Task Manager.
   b) Click File -> Run new task.
   c) Type: cmd   and press Enter.
   d) Run:
        reg delete "HKCU\Software\Microsoft\Windows NT\CurrentVersion\Winlogon" /v Shell /f
   e) Run:
        explorer.exe

3. To also restore folder handlers and remove Kimpor shortcuts from PowerShell:
        .\shell\install.ps1 -Restore

4. Only the file manager (folders and Win+E) back to Windows File Explorer:
        kimpors-dock.exe --files windows
"@
    Set-Content -LiteralPath $RecoveryFile -Value $recoveryText -Encoding UTF8
    return $recoveryText
}

# ==============================================================================
# -Restore
# ==============================================================================
if ($Restore) {
    Write-Host 'Restoring Windows Explorer shell configuration...'

    $state = $null
    if (Test-Path -LiteralPath $StateFile -PathType Leaf) {
        try {
            $state = Get-Content -LiteralPath $StateFile -Raw | ConvertFrom-Json
        } catch {
            $state = $null
        }
    }

    $restoreErrors = @()
    if ($null -ne $state -and $null -ne $state.RegistryEntries) {
        foreach ($entry in $state.RegistryEntries) {
            try {
                $current = Read-HkcuValueSnapshot -SubKey $entry.SubKey -ValueName $entry.ValueName
                $stillOwned = $current.Existed -and ($current.Value -eq $entry.Written)
                if ($stillOwned) {
                    Restore-HkcuSnapshot -Snapshot $entry.Original
                    # Verify restored state matches saved Original (S2).
                    $after = Read-HkcuValueSnapshot -SubKey $entry.SubKey -ValueName $entry.ValueName
                    $verified = if ($entry.Original.Existed) {
                        $after.Existed -and ($after.Value -eq $entry.Original.Value) -and ($after.Kind -eq $entry.Original.Kind)
                    } else {
                        -not $after.Existed
                    }
                    if (-not $verified) {
                        $restoreErrors += "Verification failed for HKCU\$($entry.SubKey) [$($entry.ValueName)]"
                    } else {
                        Write-Host "  Restored HKCU\$($entry.SubKey) [$($entry.ValueName)]"
                    }
                } elseif (-not $current.Existed) {
                    # If the guard deleted an entry without restoring a pre-existing original, restore Original now (S2)!
                    if ($entry.Original.Existed) {
                        Restore-HkcuSnapshot -Snapshot $entry.Original
                        Write-Host "  Re-applied original HKCU\$($entry.SubKey) [$($entry.ValueName)]"
                    } else {
                        Write-Host "  Already absent: HKCU\$($entry.SubKey) [$($entry.ValueName)]"
                    }
                } else {
                    Write-Host "  Skipped (no longer owned by Kimpor): HKCU\$($entry.SubKey) [$($entry.ValueName)]"
                }
            } catch {
                $restoreErrors += "HKCU\$($entry.SubKey) [$($entry.ValueName)]: $($_.Exception.Message)"
            }
        }

        if ($null -ne $state.Shortcuts) {
            foreach ($lnk in $state.Shortcuts) {
                if ($lnk -and (Test-Path -LiteralPath $lnk -PathType Leaf)) {
                    try {
                        Remove-Item -LiteralPath $lnk -Force
                        Write-Host "  Removed shortcut $lnk"
                    } catch {
                        $restoreErrors += "shortcut '$lnk': $($_.Exception.Message)"
                    }
                }
            }
        }
        if (Test-Path -LiteralPath $StartMenuDir -PathType Container) {
            $remaining = @(Get-ChildItem -LiteralPath $StartMenuDir -Force -ErrorAction SilentlyContinue)
            if ($remaining.Count -eq 0) {
                Remove-Item -LiteralPath $StartMenuDir -Force -ErrorAction SilentlyContinue
            }
        }
        # Only remove install-state.json once EVERY entry and shortcut is verified restored (S2).
        if ($restoreErrors.Count -eq 0) {
            Remove-Item -LiteralPath $StateFile -Force -ErrorAction SilentlyContinue
        } else {
            Write-Error ("Restore incomplete; kept backup at '$StateFile'. Errors: " + ($restoreErrors -join '; '))
            exit 1
        }
    } else {
        # Fallback when state file is absent: ONLY remove values clearly pointing to Kimpor binaries.
        $shellSnap = Read-HkcuValueSnapshot -SubKey $WinlogonSubKey -ValueName 'Shell'
        if ($shellSnap.Existed -and ($shellSnap.Value -as [string]) -match 'kimpor-guard\.exe') {
            Remove-HkcuValue -SubKey $WinlogonSubKey -ValueName 'Shell'
            Write-Host "  Removed Kimpor-owned HKCU\$WinlogonSubKey [Shell]"
        }
        foreach ($pair in @(
            @($null, $FolderCmdSubKey),
            @($DirShellSubKey, $DirCmdSubKey),
            @($DriveShellSubKey, $DriveCmdSubKey)
        )) {
            $verbKey = $pair[0]
            $cmdKey = $pair[1]
            $cmdSnap = Read-HkcuValueSnapshot -SubKey $cmdKey -ValueName ''
            if ($cmdSnap.Existed -and ($cmdSnap.Value -as [string]) -match 'kimpors-dock\.exe" --explorer') {
                Remove-HkcuValue -SubKey $cmdKey -ValueName ''
                $delSnap = Read-HkcuValueSnapshot -SubKey $cmdKey -ValueName 'DelegateExecute'
                if ($delSnap.Existed -and ($delSnap.Value -as [string]) -eq '') {
                    Remove-HkcuValue -SubKey $cmdKey -ValueName 'DelegateExecute'
                }
                if ($verbKey) {
                    $vSnap = Read-HkcuValueSnapshot -SubKey $verbKey -ValueName ''
                    if ($vSnap.Existed -and ($vSnap.Value -as [string]) -eq 'open') {
                        Remove-HkcuValue -SubKey $verbKey -ValueName ''
                    }
                }
                Write-Host "  Removed Kimpor-owned folder handler HKCU\$cmdKey"
            }
        }
    }

    Restore-WinE

    Write-Host ''
    Write-Host 'Restore complete. Sign out and sign back in (or run explorer.exe) to return to Windows Explorer.'
    exit 0
}

# ==============================================================================
# Install / -ReplaceShell
# ==============================================================================
$src = Resolve-SourceDirectory -Explicit $SourceDir
if (-not (Test-Path -LiteralPath $src -PathType Container)) {
    Write-Error "Source directory does not exist: $src"
    exit 1
}

if ($ReplaceShell) {
    $problems = @()
    foreach ($bin in $RequiredBins) {
        $full = Join-Path $src $bin
        if (-not (Test-Path -LiteralPath $full -PathType Leaf)) {
            $problems += "$bin (missing)"
        } elseif (-not (Test-ValidWindowsPeExe -Path $full)) {
            $problems += "$bin (not a valid Windows PE executable)"
        }
    }
    if ($problems.Count -gt 0) {
        Write-Error ("Refusing -ReplaceShell: invalid or missing required program(s) in '{0}': {1}" -f $src, ($problems -join ', '))
        exit 1
    }
}

# Stage into a fresh versioned directory so running binaries are never mixed or overwritten in place.
$versionsRoot = Join-Path $InstallDir 'versions'
$versionPattern = '^v-\d{8}-\d{6}-\d+-[0-9a-f]{6}$'
$versionId = "v-{0}-{1}-{2}" -f (Get-Date -Format 'yyyyMMdd-HHmmss'), $PID, ([Guid]::NewGuid().ToString('N').Substring(0, 6))
$stageDir = Join-Path $versionsRoot $versionId
New-Item -ItemType Directory -Path $stageDir -Force | Out-Null

# Programs that implement side-effect-free `--self-test` (S1).
$SelfTestBins = $RequiredBins

$stagedCount = 0
try {
    foreach ($bin in $RequiredBins) {
        $from = Join-Path $src $bin
        $to = Join-Path $stageDir $bin
        if (Test-Path -LiteralPath $from -PathType Leaf) {
            if (-not (Test-ValidWindowsPeExe -Path $from)) {
                throw "Refusing to install '$from': not a valid Windows PE executable with usable code sections and entry point."
            }
            Copy-Item -LiteralPath $from -Destination $to -Force
            if (-not (Test-ValidWindowsPeExe -Path $to)) {
                throw "Staged binary failed PE validation after copy: '$to'"
            }
            if ($bin -in $SelfTestBins) {
                if (-not (Test-StagedProgramSelfTest -ExePath $to)) {
                    throw "Staged binary failed --self-test verification: '$to'"
                }
            }
            $stagedCount++
            Write-Host "  Staged and verified $bin -> $to"
        } elseif ($ReplaceShell) {
            throw "Required program missing during staging: $from"
        } else {
            Write-Warning "Optional binary not found in '$src': $bin"
        }
    }

    if ($stagedCount -eq 0) {
        throw "No valid Kimpor binaries found in '$src'. Build with 'cargo build --release' first."
    }
} catch {
    Remove-Item -LiteralPath $stageDir -Recurse -Force -ErrorAction SilentlyContinue
    Write-Error $_.Exception.Message
    exit 1
}

if (-not $ReplaceShell) {
    $shortcutTx = Install-ShortcutsTransactional -BinDir $stageDir
    Write-Host "  Updated Start Menu shortcuts in $StartMenuDir"
    $recoveryText = Write-RecoveryInstructions
    Write-Host "  Saved emergency recovery guide -> $RecoveryFile"
    Write-Host ''
    Write-Host "Staged to $stageDir. Windows Explorer is still your active shell."
    Write-Host "  Preview safely : & `"$(Join-Path $stageDir 'kimpor-shell.exe')`" --preview"
    Write-Host "  Switch on      : .\shell\install.ps1 -ReplaceShell"
    exit 0
}

# Post-stage absolute path & self-test validation before touching any registry key or shortcut (S1, S8).
$guardInstalled = [System.IO.Path]::GetFullPath((Join-Path $stageDir 'kimpor-guard.exe'))
$explorerInstalled = [System.IO.Path]::GetFullPath((Join-Path $stageDir 'kimpors-dock.exe'))
foreach ($bin in $RequiredBins) {
    $dest = [System.IO.Path]::GetFullPath((Join-Path $stageDir $bin))
    if (-not (Test-ValidWindowsPeExe -Path $dest)) {
        Remove-Item -LiteralPath $stageDir -Recurse -Force -ErrorAction SilentlyContinue
        Write-Error "Refusing -ReplaceShell: staged binary invalid at '$dest'"
        exit 1
    }
}

$folderCmd = "`"$explorerInstalled`" --explorer `"%1`""
$plannedWrites = @(
    @{ SubKey = $FolderCmdSubKey;  ValueName = '';                Value = $folderCmd;      Kind = 'String' },
    @{ SubKey = $FolderCmdSubKey;  ValueName = 'DelegateExecute'; Value = '';              Kind = 'String' },
    @{ SubKey = $DirShellSubKey;   ValueName = '';                Value = 'open';          Kind = 'String' },
    @{ SubKey = $DirCmdSubKey;     ValueName = '';                Value = $folderCmd;      Kind = 'String' },
    @{ SubKey = $DirCmdSubKey;     ValueName = 'DelegateExecute'; Value = '';              Kind = 'String' },
    @{ SubKey = $DriveShellSubKey; ValueName = '';                Value = 'open';          Kind = 'String' },
    @{ SubKey = $DriveCmdSubKey;   ValueName = '';                Value = $folderCmd;      Kind = 'String' },
    @{ SubKey = $DriveCmdSubKey;   ValueName = 'DelegateExecute'; Value = '';              Kind = 'String' },
    # Write Winlogon\Shell LAST so a failure in any earlier step never leaves Shell half-configured.
    @{ SubKey = $WinlogonSubKey;   ValueName = 'Shell';           Value = $guardInstalled; Kind = 'String' }
)

# Preserve original pre-Kimpor snapshots if upgrading an existing Kimpor install.
$priorOriginals = @{}
if (Test-Path -LiteralPath $StateFile -PathType Leaf) {
    try {
        $prevState = Get-Content -LiteralPath $StateFile -Raw | ConvertFrom-Json
        if ($null -ne $prevState -and $null -ne $prevState.RegistryEntries) {
            foreach ($e in $prevState.RegistryEntries) {
                $k = "$($e.SubKey)|$($e.ValueName)"
                $priorOriginals[$k] = $e.Original
            }
        }
    } catch {
        $priorOriginals = @{}
    }
}

$rollbackList = New-Object System.Collections.ArrayList
$stateEntries = New-Object System.Collections.ArrayList
$shortcutTx = $null
$recoveryText = ''

$switchedOn = @{}
foreach ($pair in @(@($FolderCmdSubKey, $null), @($DirCmdSubKey, $DirShellSubKey), @($DriveCmdSubKey, $DriveShellSubKey))) {
    if (Test-KimporCommand $pair[0]) {
        $switchedOn[$pair[0]] = $true
        if ($pair[1]) { $switchedOn[$pair[1]] = $true }
    }
}

try {
    # 1. Registry transaction first (shortcuts are NOT touched if registry writes fail - S8).
    foreach ($w in $plannedWrites) {
        $preRunSnap = Read-HkcuValueSnapshot -SubKey $w.SubKey -ValueName $w.ValueName
        $k = "$($w.SubKey)|$($w.ValueName)"
        $originalSnap = if ($priorOriginals.ContainsKey($k)) {
            $priorOriginals[$k]
        } elseif ($switchedOn.ContainsKey($w.SubKey)) {
            Read-SwitchBackup -SubKey $w.SubKey -ValueName $w.ValueName
        } else {
            $preRunSnap
        }

        Write-HkcuValue -SubKey $w.SubKey -ValueName $w.ValueName -Value $w.Value -Kind $w.Kind
        [void]$rollbackList.Add($preRunSnap)
        [void]$stateEntries.Add([ordered]@{
            SubKey    = $w.SubKey
            ValueName = $w.ValueName
            Written   = $w.Value
            Original  = $originalSnap
        })
    }

    # 2. Update shortcuts transactionally AFTER registry writes succeed (rolled back on failure - S8).
    $shortcutTx = Install-ShortcutsTransactional -BinDir $stageDir
    Write-Host "  Updated Start Menu shortcuts in $StartMenuDir"

    # 3. Write install-state.json atomically (S8).
    $stateObj = [ordered]@{
        VersionDir      = $stageDir
        RegistryEntries = @($stateEntries)
        Shortcuts       = @($shortcutTx.Created)
    }
    $stateJson = $stateObj | ConvertTo-Json -Depth 6
    Write-FileAtomicUtf8 -Path $StateFile -Content $stateJson

    # 4. Write emergency recovery guide beside install.
    $recoveryText = Write-RecoveryInstructions
    Write-Host "  Saved emergency recovery guide -> $RecoveryFile"
} catch {
    $primaryErr = $_.Exception.Message
    Write-Warning "Error during -ReplaceShell: $primaryErr. Rolling back shortcuts and registry changes..."
    $rollbackErrors = @()

    if ($null -ne $shortcutTx) {
        $rollbackErrors += @(Restore-ShortcutTransaction -Tx $shortcutTx)
    }
    for ($i = $rollbackList.Count - 1; $i -ge 0; $i--) {
        try {
            Restore-HkcuSnapshot -Snapshot $rollbackList[$i]
        } catch {
            $snap = $rollbackList[$i]
            $errMsg = "registry HKCU\$($snap.SubKey) [$($snap.ValueName)]: $($_.Exception.Message)"
            Write-Warning "Rollback error ($errMsg)"
            $rollbackErrors += $errMsg
        }
    }
    try {
        if (Test-Path -LiteralPath $stageDir -PathType Container) {
            Remove-Item -LiteralPath $stageDir -Recurse -Force
        }
    } catch {
        $errMsg = "staging dir '$stageDir': $($_.Exception.Message)"
        Write-Warning "Rollback error ($errMsg)"
        $rollbackErrors += $errMsg
    }

    if ($rollbackErrors.Count -gt 0) {
        Write-Error ("Install failed ($primaryErr) AND rollback had errors: " + ($rollbackErrors -join '; '))
    } else {
        Write-Error "Install failed and was rolled back cleanly: $primaryErr"
    }
    exit 1
}

# Keep current and previous Kimpor version directories ONLY; never touch unrelated folders under versions\ (S8).
$allVersions = @(
    Get-ChildItem -LiteralPath $versionsRoot -Directory -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -match $versionPattern } |
        Sort-Object LastWriteTimeUtc -Descending
)
if ($allVersions.Count -gt 2) {
    foreach ($old in $allVersions | Select-Object -Skip 2) {
        if ($old.FullName -ne $stageDir) {
            Remove-Item -LiteralPath $old.FullName -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}

Write-Host ''
Write-Host "Kimpor Shell staged at $stageDir (takes effect at next sign-in)."
Write-Host "  Winlogon\\Shell -> $guardInstalled"
Write-Host ''
Write-Host $recoveryText
exit 0
