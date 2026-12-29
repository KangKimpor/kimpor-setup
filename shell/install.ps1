<#
.SYNOPSIS
    Installs Kimpor Shell binaries and optionally switches Windows' user shell to kimpor-guard.exe.

.DESCRIPTION
    Default (no switches): copies available binaries to %LOCALAPPDATA%\KimporsDock\bin and adds
    Start Menu shortcuts without modifying Winlogon or folder handlers.
    -ReplaceShell: verifies all four programs exist (kimpor-guard.exe, kimpor-shell.exe,
    kimpor-explorer.exe, kimpors-dock.exe), installs them, registers HKCU folder handlers for
    Kimpor Explorer, and sets HKCU\Software\Microsoft\Windows NT\CurrentVersion\Winlogon\Shell
    to kimpor-guard.exe.
    -Restore: reverses all registry changes and Start Menu shortcuts, restoring Windows Explorer.
#>
[CmdletBinding()]
param(
    [switch]$ReplaceShell,
    [switch]$Restore,
    [string]$SourceDir,
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA 'KimporsDock\bin')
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

$WinlogonKey = 'HKCU:\Software\Microsoft\Windows NT\CurrentVersion\Winlogon'
$FolderCmdKey = 'HKCU:\Software\Classes\Folder\shell\open\command'
$DirCmdKey = 'HKCU:\Software\Classes\Directory\shell\open\command'
$StartMenuDir = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\Kimpor'
$ConfigDir = if ($env:KIMPOR_CONFIG_DIR) { $env:KIMPOR_CONFIG_DIR } else { Join-Path $env:APPDATA 'KimporsDock' }
$BackupFile = Join-Path $ConfigDir 'install-backup.json'

function Resolve-SourceDirectory {
    param([string]$Explicit)
    if ($Explicit) {
        return $Explicit
    }
    $candidates = @(
        $PSScriptRoot,
        (Join-Path $PSScriptRoot '..\target\release'),
        (Join-Path $PSScriptRoot '..\dist')
    )
    foreach ($dir in $candidates) {
        if ((Test-Path -LiteralPath (Join-Path $dir 'kimpor-guard.exe')) -and
            (Test-Path -LiteralPath (Join-Path $dir 'kimpor-shell.exe'))) {
            return (Resolve-Path -LiteralPath $dir).Path
        }
    }
    return $PSScriptRoot
}

function Get-RegistryDefaultValue {
    param([string]$Path)
    if (-not (Test-Path -LiteralPath $Path)) {
        return $null
    }
    try {
        $item = Get-ItemProperty -LiteralPath $Path -Name '(default)' -ErrorAction Stop
        return $item.'(default)'
    } catch {
        return $null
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
    New-Item -ItemType Directory -Path $StartMenuDir -Force | Out-Null

    $shellExe = Join-Path $BinDir 'kimpor-shell.exe'
    $guardExe = Join-Path $BinDir 'kimpor-guard.exe'
    $explorerExe = Join-Path $BinDir 'kimpor-explorer.exe'

    if (Test-Path -LiteralPath $explorerExe) {
        New-ShortcutFile `
            -ShortcutPath (Join-Path $StartMenuDir 'Kimpor Explorer.lnk') `
            -TargetPath $explorerExe `
            -Description 'Kimpor File Explorer'
    }
    if (Test-Path -LiteralPath $shellExe) {
        New-ShortcutFile `
            -ShortcutPath (Join-Path $StartMenuDir 'Kimpor Shell (Preview).lnk') `
            -TargetPath $shellExe `
            -Arguments '--preview' `
            -Description 'Preview Kimpor Desktop and Taskbar beside Explorer'
    }
    if (Test-Path -LiteralPath $guardExe) {
        New-ShortcutFile `
            -ShortcutPath (Join-Path $StartMenuDir 'Restore Windows Explorer.lnk') `
            -TargetPath $guardExe `
            -Arguments '--restore' `
            -Description 'Restore Windows Explorer as your desktop shell'
    }
}

function Remove-HandlerIfOwned {
    param(
        [string]$KeyPath,
        [string]$BackupValue
    )
    if ($null -ne $BackupValue -and $BackupValue -ne '') {
        New-Item -Path $KeyPath -Force | Out-Null
        Set-ItemProperty -LiteralPath $KeyPath -Name '(default)' -Value $BackupValue
        return
    }
    $current = Get-RegistryDefaultValue -Path $KeyPath
    if ($current -and $current -match 'kimpor-explorer\.exe') {
        Remove-Item -LiteralPath $KeyPath -Recurse -Force -ErrorAction SilentlyContinue
    }
}

if ($Restore) {
    Write-Host 'Restoring Windows Explorer shell configuration...'

    if (Test-Path -LiteralPath $WinlogonKey) {
        $existing = Get-ItemProperty -LiteralPath $WinlogonKey -Name 'Shell' -ErrorAction SilentlyContinue
        if ($null -ne $existing) {
            Remove-ItemProperty -LiteralPath $WinlogonKey -Name 'Shell' -ErrorAction Stop
            Write-Host '  Removed HKCU Winlogon\Shell value.'
        } else {
            Write-Host '  HKCU Winlogon\Shell was already absent.'
        }
    }

    $backup = $null
    if (Test-Path -LiteralPath $BackupFile) {
        try {
            $backup = Get-Content -LiteralPath $BackupFile -Raw | ConvertFrom-Json
        } catch {
            $backup = $null
        }
    }

    $origFolder = if ($backup) { $backup.FolderCommand } else { $null }
    $origDir = if ($backup) { $backup.DirectoryCommand } else { $null }
    Remove-HandlerIfOwned -KeyPath $FolderCmdKey -BackupValue $origFolder
    Remove-HandlerIfOwned -KeyPath $DirCmdKey -BackupValue $origDir
    if (Test-Path -LiteralPath $BackupFile) {
        Remove-Item -LiteralPath $BackupFile -Force -ErrorAction SilentlyContinue
    }
    Write-Host '  Restored HKCU folder handlers.'

    if (Test-Path -LiteralPath $StartMenuDir) {
        Remove-Item -LiteralPath $StartMenuDir -Recurse -Force -ErrorAction SilentlyContinue
        Write-Host '  Removed Kimpor Start Menu shortcuts.'
    }

    Write-Host ''
    Write-Host 'Restore complete. Sign out and sign back in to return to Windows Explorer.'
    exit 0
}

$src = Resolve-SourceDirectory -Explicit $SourceDir
if (-not (Test-Path -LiteralPath $src)) {
    Write-Error "Source directory does not exist: $src"
    exit 1
}

if ($ReplaceShell) {
    # Strict pre-flight check: refuse -ReplaceShell if ANY required program is missing.
    $missing = @()
    foreach ($bin in $RequiredBins) {
        $full = Join-Path $src $bin
        if (-not (Test-Path -LiteralPath $full -PathType Leaf)) {
            $missing += $bin
        }
    }
    if ($missing.Count -gt 0) {
        Write-Error ("Refusing -ReplaceShell: missing required program(s) in '{0}': {1}" -f $src, ($missing -join ', '))
        exit 1
    }
}

New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null

$copied = 0
foreach ($bin in $RequiredBins) {
    $from = Join-Path $src $bin
    $to = Join-Path $InstallDir $bin
    if (Test-Path -LiteralPath $from -PathType Leaf) {
        Copy-Item -LiteralPath $from -Destination $to -Force
        $copied++
        Write-Host "  Installed $bin -> $to"
    } elseif ($ReplaceShell) {
        Write-Error "Refusing -ReplaceShell: failed to find $from"
        exit 1
    } else {
        Write-Warning "Optional binary not found in '$src': $bin"
    }
}

if ($copied -eq 0) {
    Write-Error "No Kimpor binaries found in '$src'. Build with 'cargo build --release' first."
    exit 1
}

Install-Shortcuts -BinDir $InstallDir
Write-Host "  Added Start Menu shortcuts in $StartMenuDir"

if (-not $ReplaceShell) {
    Write-Host ''
    Write-Host "Installed to $InstallDir. Windows Explorer is still your active shell."
    Write-Host "  Preview safely : & `"$InstallDir\kimpor-shell.exe`" --preview"
    Write-Host "  Switch on      : .\shell\install.ps1 -ReplaceShell"
    exit 0
}

# Post-copy verification before writing any registry value.
foreach ($bin in $RequiredBins) {
    $dest = Join-Path $InstallDir $bin
    if (-not (Test-Path -LiteralPath $dest -PathType Leaf)) {
        Write-Error "Refusing -ReplaceShell: installed binary missing at '$dest'"
        exit 1
    }
}

# Backup existing HKCU folder handlers once before overwriting.
New-Item -ItemType Directory -Path $ConfigDir -Force | Out-Null
if (-not (Test-Path -LiteralPath $BackupFile)) {
    $backupObj = [ordered]@{
        FolderCommand    = Get-RegistryDefaultValue -Path $FolderCmdKey
        DirectoryCommand = Get-RegistryDefaultValue -Path $DirCmdKey
    }
    $backupObj | ConvertTo-Json | Set-Content -LiteralPath $BackupFile -Encoding UTF8
}

$explorerInstalled = Join-Path $InstallDir 'kimpor-explorer.exe'
$guardInstalled = Join-Path $InstallDir 'kimpor-guard.exe'
$folderCmd = "`"$explorerInstalled`" `"%1`""

New-Item -Path $FolderCmdKey -Force | Out-Null
Set-ItemProperty -LiteralPath $FolderCmdKey -Name '(default)' -Value $folderCmd
New-Item -Path $DirCmdKey -Force | Out-Null
Set-ItemProperty -LiteralPath $DirCmdKey -Name '(default)' -Value $folderCmd
Write-Host "  Registered HKCU folder handlers -> $folderCmd"

New-Item -Path $WinlogonKey -Force | Out-Null
Set-ItemProperty -LiteralPath $WinlogonKey -Name 'Shell' -Value $guardInstalled -Type String
Write-Host "  Set HKCU Winlogon\Shell -> $guardInstalled"

Write-Host ''
Write-Host 'Kimpor Shell is now configured for your user account.'
Write-Host '  1. Sign out and sign back in to start Kimpor Shell.'
Write-Host '  2. Emergency escape at sign-in: hold Shift while signing in.'
Write-Host "  3. Restore Explorer anytime   : & `"$guardInstalled`" --restore"
Write-Host '     or                         : .\shell\install.ps1 -Restore'
exit 0
