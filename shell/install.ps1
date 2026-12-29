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
    'kimpor-explorer.exe',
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
        if ($info.Length -lt 512) {
            return $false
        }
        $stream = [System.IO.File]::OpenRead($Path)
        try {
            $dos = New-Object byte[] 64
            if ($stream.Read($dos, 0, 64) -ne 64) { return $false }
            if ($dos[0] -ne 0x4D -or $dos[1] -ne 0x5A) { return $false } # 'MZ'
            $peOffset = [BitConverter]::ToInt32($dos, 0x3C)
            if ($peOffset -lt 64 -or ($peOffset + 26) -gt $info.Length) { return $false }
            [void]$stream.Seek($peOffset, [System.IO.SeekOrigin]::Begin)
            $hdr = New-Object byte[] 26
            if ($stream.Read($hdr, 0, 26) -ne 26) { return $false }
            # 'PE\0\0'
            if ($hdr[0] -ne 0x50 -or $hdr[1] -ne 0x45 -or $hdr[2] -ne 0x00 -or $hdr[3] -ne 0x00) {
                return $false
            }
            $machine = [BitConverter]::ToUInt16($hdr, 4)
            # AMD64 (0x8664), ARM64 (0xAA64), I386 (0x014C)
            if ($machine -notin @(0x8664, 0xAA64, 0x014C)) { return $false }
            $optMagic = [BitConverter]::ToUInt16($hdr, 24)
            # PE32 (0x10B) or PE32+ (0x20B)
            if ($optMagic -notin @(0x010B, 0x020B)) { return $false }
            return $true
        } finally {
            $stream.Dispose()
        }
    } catch {
        return $false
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

function New-ShortcutFile {
    param(
        [string]$ShortcutPath,
        [string]$TargetPath,
        [string]$Arguments = '',
        [string]$Description = ''
    )
    $wsh = New-Object -ComObject WScript.Shell
    $lnk = $wsh.CreateShortcut($ShortcutPath)
    $lnk.TargetPath = $TargetPath
    if ($Arguments) { $lnk.Arguments = $Arguments }
    if ($Description) { $lnk.Description = $Description }
    $lnk.WorkingDirectory = Split-Path -Parent $TargetPath
    $lnk.Save()
}

function Install-Shortcuts {
    param([string]$BinDir)
    if (-not (Test-Path -LiteralPath $StartMenuDir)) {
        New-Item -ItemType Directory -Path $StartMenuDir -Force | Out-Null
    }
    $created = @()

    $shellExe = Join-Path $BinDir 'kimpor-shell.exe'
    $guardExe = Join-Path $BinDir 'kimpor-guard.exe'
    $explorerExe = Join-Path $BinDir 'kimpor-explorer.exe'

    if (Test-Path -LiteralPath $explorerExe -PathType Leaf) {
        $p = Join-Path $StartMenuDir 'Kimpor Explorer.lnk'
        New-ShortcutFile -ShortcutPath $p -TargetPath $explorerExe -Description 'Kimpor File Explorer'
        $created += $p
    }
    if (Test-Path -LiteralPath $shellExe -PathType Leaf) {
        $p = Join-Path $StartMenuDir 'Kimpor Shell (Preview).lnk'
        New-ShortcutFile -ShortcutPath $p -TargetPath $shellExe -Arguments '--preview' -Description 'Preview Kimpor Desktop and Taskbar beside Explorer'
        $created += $p
    }
    if (Test-Path -LiteralPath $guardExe -PathType Leaf) {
        $p = Join-Path $StartMenuDir 'Restore Windows Explorer.lnk'
        New-ShortcutFile -ShortcutPath $p -TargetPath $guardExe -Arguments '--restore' -Description 'Restore Windows Explorer as your desktop shell'
        $created += $p
    }
    return $created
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

    if ($null -ne $state -and $null -ne $state.RegistryEntries) {
        foreach ($entry in $state.RegistryEntries) {
            $current = Read-HkcuValueSnapshot -SubKey $entry.SubKey -ValueName $entry.ValueName
            $stillOwned = $current.Existed -and ($current.Value -eq $entry.Written)
            if ($stillOwned) {
                Restore-HkcuSnapshot -Snapshot $entry.Original
                Write-Host "  Restored HKCU\$($entry.SubKey) [$($entry.ValueName)]"
            } elseif (-not $current.Existed) {
                Write-Host "  Already absent: HKCU\$($entry.SubKey) [$($entry.ValueName)]"
            } else {
                Write-Host "  Skipped (no longer owned by Kimpor): HKCU\$($entry.SubKey) [$($entry.ValueName)]"
            }
        }

        if ($null -ne $state.Shortcuts) {
            foreach ($lnk in $state.Shortcuts) {
                if ($lnk -and (Test-Path -LiteralPath $lnk -PathType Leaf)) {
                    Remove-Item -LiteralPath $lnk -Force -ErrorAction SilentlyContinue
                    Write-Host "  Removed shortcut $lnk"
                }
            }
        }
        if (Test-Path -LiteralPath $StartMenuDir -PathType Container) {
            $remaining = @(Get-ChildItem -LiteralPath $StartMenuDir -Force -ErrorAction SilentlyContinue)
            if ($remaining.Count -eq 0) {
                Remove-Item -LiteralPath $StartMenuDir -Force -ErrorAction SilentlyContinue
            }
        }
        Remove-Item -LiteralPath $StateFile -Force -ErrorAction SilentlyContinue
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
            if ($cmdSnap.Existed -and ($cmdSnap.Value -as [string]) -match 'kimpor-explorer\.exe') {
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
$versionId = "v-{0}-{1}-{2}" -f (Get-Date -Format 'yyyyMMdd-HHmmss'), $PID, ([Guid]::NewGuid().ToString('N').Substring(0, 6))
$stageDir = Join-Path $versionsRoot $versionId
New-Item -ItemType Directory -Path $stageDir -Force | Out-Null

$stagedCount = 0
try {
    foreach ($bin in $RequiredBins) {
        $from = Join-Path $src $bin
        $to = Join-Path $stageDir $bin
        if (Test-Path -LiteralPath $from -PathType Leaf) {
            if (-not (Test-ValidWindowsPeExe -Path $from)) {
                throw "Refusing to install '$from': not a valid Windows PE executable."
            }
            Copy-Item -LiteralPath $from -Destination $to -Force
            if (-not (Test-ValidWindowsPeExe -Path $to)) {
                throw "Staged binary failed validation after copy: '$to'"
            }
            $stagedCount++
            Write-Host "  Staged $bin -> $to"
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

$shortcuts = @(Install-Shortcuts -BinDir $stageDir)
Write-Host "  Updated Start Menu shortcuts in $StartMenuDir"
$recoveryText = Write-RecoveryInstructions
Write-Host "  Saved emergency recovery guide -> $RecoveryFile"

if (-not $ReplaceShell) {
    Write-Host ''
    Write-Host "Staged to $stageDir. Windows Explorer is still your active shell."
    Write-Host "  Preview safely : & `"$(Join-Path $stageDir 'kimpor-shell.exe')`" --preview"
    Write-Host "  Switch on      : .\shell\install.ps1 -ReplaceShell"
    exit 0
}

# Post-stage absolute path validation before writing any registry value.
$guardInstalled = [System.IO.Path]::GetFullPath((Join-Path $stageDir 'kimpor-guard.exe'))
$explorerInstalled = [System.IO.Path]::GetFullPath((Join-Path $stageDir 'kimpor-explorer.exe'))
foreach ($bin in $RequiredBins) {
    $dest = [System.IO.Path]::GetFullPath((Join-Path $stageDir $bin))
    if (-not (Test-ValidWindowsPeExe -Path $dest)) {
        Remove-Item -LiteralPath $stageDir -Recurse -Force -ErrorAction SilentlyContinue
        Write-Error "Refusing -ReplaceShell: staged binary invalid at '$dest'"
        exit 1
    }
}

$folderCmd = "`"$explorerInstalled`" `"%1`""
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

try {
    foreach ($w in $plannedWrites) {
        $preRunSnap = Read-HkcuValueSnapshot -SubKey $w.SubKey -ValueName $w.ValueName
        $k = "$($w.SubKey)|$($w.ValueName)"
        $originalSnap = if ($priorOriginals.ContainsKey($k)) { $priorOriginals[$k] } else { $preRunSnap }

        Write-HkcuValue -SubKey $w.SubKey -ValueName $w.ValueName -Value $w.Value -Kind $w.Kind
        [void]$rollbackList.Add($preRunSnap)
        [void]$stateEntries.Add([ordered]@{
            SubKey    = $w.SubKey
            ValueName = $w.ValueName
            Written   = $w.Value
            Original  = $originalSnap
        })
    }

    if (-not (Test-Path -LiteralPath $ConfigDir)) {
        New-Item -ItemType Directory -Path $ConfigDir -Force | Out-Null
    }
    $stateObj = [ordered]@{
        VersionDir      = $stageDir
        RegistryEntries = @($stateEntries)
        Shortcuts       = @($shortcuts)
    }
    $stateObj | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $StateFile -Encoding UTF8
} catch {
    Write-Warning "Error during -ReplaceShell: $($_.Exception.Message). Rolling back registry changes..."
    for ($i = $rollbackList.Count - 1; $i -ge 0; $i--) {
        try { Restore-HkcuSnapshot -Snapshot $rollbackList[$i] } catch {}
    }
    Remove-Item -LiteralPath $stageDir -Recurse -Force -ErrorAction SilentlyContinue
    Write-Error "Install failed and was rolled back: $($_.Exception.Message)"
    exit 1
}

# Keep current and previous version directories (prune anything older than the newest 2).
$allVersions = @(Get-ChildItem -LiteralPath $versionsRoot -Directory -ErrorAction SilentlyContinue | Sort-Object LastWriteTimeUtc -Descending)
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
