param(
    [switch]$RestoreExplorer,
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA 'KimporsDock')
)

$ErrorActionPreference = 'Stop'

$classesRel = 'Software\Classes'
$softwareRel = 'Software'
$progId = 'KimporsDock.Files.Archive'
$appName = 'KimporsDock.Files'
$winEClsid = 'CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}'
$shellClassVerbs = @(
    @{ Clsid = 'CLSID\{645FF040-5081-101B-9F08-00AA002F954E}'; Target = 'shell:RecycleBinFolder' },
    @{ Clsid = 'CLSID\{20D04FE0-3AEA-1069-A2D8-08002B30309D}'; Target = 'shell:MyComputerFolder' }
)
$archiveExts = @('.zip', '.7z', '.rar', '.tar', '.tgz', '.txz', '.tzst', '.tbz2', '.tbz', '.gz', '.bz2', '.xz', '.zst')
$archiveVerbs = @('CompressedFolder\shell\open', 'ArchiveFolder\shell\open')
$backupRel = "$softwareRel\$appName\FolderHandlerBackup"
$folderBackups = @(
    @{ Class = 'Directory'; Default = 'ShellDefault'; Open = 'OpenCommand'; Saved = 'Saved' },
    @{ Class = 'Drive'; Default = 'DriveShellDefault'; Open = 'DriveOpenCommand'; Saved = 'DriveSaved' }
)
$dialogName = 'kimpors_files_dialog.dll'
$dialogClsids = @('{DC1C5A9C-E88A-4DDE-A5A1-60F82A20AEF7}', '{C0B4E2F3-BA21-4773-8DBA-335EC946EB8B}')

$hkcu = [Microsoft.Win32.Registry]::CurrentUser
$hklm = [Microsoft.Win32.Registry]::LocalMachine
$utf8NoBom = [System.Text.UTF8Encoding]::new($false)

function Get-RegValue([Microsoft.Win32.RegistryKey]$root, [string]$subPath, [string]$name) {
    $k = $root.OpenSubKey($subPath, $false)
    if (-not $k) { return $null }
    try { return $k.GetValue($name, $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames) } finally { $k.Dispose() }
}

function Set-RegValue([Microsoft.Win32.RegistryKey]$root, [string]$subPath, [string]$name, [object]$value, [Microsoft.Win32.RegistryValueKind]$kind = [Microsoft.Win32.RegistryValueKind]::String) {
    # CreateSubKey maps to RegCreateKeyEx: opens existing key preserving all values, or creates it.
    $k = $root.CreateSubKey($subPath)
    if (-not $k) { throw "Failed to open/create registry key $subPath" }
    try { $k.SetValue($name, $value, $kind) } finally { $k.Dispose() }
}

function Remove-RegValue([Microsoft.Win32.RegistryKey]$root, [string]$subPath, [string]$name) {
    $k = $root.OpenSubKey($subPath, $true)
    if (-not $k) { return }
    try { $k.DeleteValue($name, $false) } finally { $k.Dispose() }
}

function Remove-RegTree([Microsoft.Win32.RegistryKey]$root, [string]$subPath) {
    $k = $root.OpenSubKey($subPath, $false)
    if (-not $k) { return }
    $k.Dispose()
    $root.DeleteSubKeyTree($subPath, $true)
}

function Get-VerbCommand([string]$relVerb) {
    return [string](Get-RegValue $hkcu "$classesRel\$relVerb\command" '')
}

function Get-CommandProgram([string]$cmd) {
    if ([string]::IsNullOrWhiteSpace($cmd)) { return $null }
    $s = $cmd.Trim()
    $exe = if ($s.StartsWith('"')) { ($s.Substring(1) -split '"', 2)[0] } else { ($s -split ' ', 2)[0] }
    if ($exe) { return [Environment]::ExpandEnvironmentVariables($exe) }
}

function Test-FilesExecutable([string]$path) {
    ($path -split '[\\/]')[-1] -in @('kimporfiles.exe', 'kimpors-files.exe')
}

function Remove-OurVerb([string]$verb) {
    $exe = Get-CommandProgram (Get-VerbCommand $verb)
    if (Test-FilesExecutable $exe) {
        Remove-RegTree $hkcu "$classesRel\$verb"
    }
}

function Restore-FolderHandlers {
    # Keep the backup format and ownership checks in rf_win::default_fm_undo.
    foreach ($entry in $folderBackups) {
        if ($null -eq (Get-RegValue $hkcu $backupRel $entry.Saved)) { continue }
        $verb = "$($entry.Class)\shell\open"
        $shell = "$classesRel\$($entry.Class)\shell"
        $auto = if ($entry.Class -eq 'Directory') { Get-RegValue $hkcu $backupRel 'AutoDirectory' }
        if ($null -ne $auto -and (Get-VerbCommand $verb) -cne $auto) { continue }

        $previousDefault = [string](Get-RegValue $hkcu $backupRel $entry.Default)
        $previousOpen = [string](Get-RegValue $hkcu $backupRel $entry.Open)
        if ($previousOpen) {
            $program = Get-CommandProgram $previousOpen
            if (-not $program -or ($program -match '^(?:[A-Za-z]:[\\/]|[\\/]{2})' -and -not (Test-Path -LiteralPath $program))) {
                $previousOpen = ''
                $previousDefault = ''
            }
        }
        if ($previousOpen) {
            Set-RegValue $hkcu "$classesRel\$verb\command" '' $previousOpen
            Remove-RegValue $hkcu "$classesRel\$verb\command" 'DelegateExecute'
        } else {
            Remove-RegTree $hkcu "$classesRel\$verb"
        }
        # A later choice of default verb still belongs to the user.
        if ($null -ne $auto -and (Get-RegValue $hkcu $shell '') -cne 'open') { continue }
        if ($previousDefault) {
            Set-RegValue $hkcu $shell '' $previousDefault
        } else {
            Remove-RegValue $hkcu $shell ''
        }
    }
    Remove-RegTree $hkcu $backupRel
}

function Remove-OurDialogRegistration {
    # Files registers a versioned copy of this DLL, so match its name as dialog_reg::disable does.
    foreach ($clsid in $dialogClsids) {
        $class = "$classesRel\CLSID\$clsid"
        $server = "$class\InprocServer32"
        $dll = [string](Get-RegValue $hkcu $server '')
        if (($dll -split '[\\/]')[-1] -ine $dialogName) { continue }
        Remove-RegTree $hkcu $server
        $key = $hkcu.OpenSubKey($class)
        if ($key) {
            try { $empty = $key.SubKeyCount -eq 0 -and $key.ValueCount -eq 0 } finally { $key.Dispose() }
            if ($empty) { $hkcu.DeleteSubKey($class, $false) }
        }
    }
}

function Get-IconFile([string]$value) {
    return ($value.Trim().TrimStart('@') -replace ',\s*[+-]?\d+\s*$', '').Trim().Trim('"')
}

function Set-CommandVerb([string]$relSub, [string]$cmd) {
    Set-RegValue $hkcu "$classesRel\$relSub" '' $cmd
    Set-RegValue $hkcu "$classesRel\$relSub" 'DelegateExecute' ''
}

function Stop-InstalledDock([string]$dockExe) {
    $matching = @(Get-Process -Name 'kimpors-dock' -ErrorAction SilentlyContinue | Where-Object {
        try { $_.Path -ieq $dockExe } catch { $false }
    })
    if ($matching.Count -eq 0) { return $false }
    if (Test-Path -LiteralPath $dockExe) {
        & $dockExe --quit | Out-Null
    }
    $deadline = [DateTime]::UtcNow.AddSeconds(5)
    while ([DateTime]::UtcNow -lt $deadline) {
        $alive = @($matching | Where-Object { -not $_.HasExited })
        if ($alive.Count -eq 0) { return $true }
        Start-Sleep -Milliseconds 100
    }
    foreach ($p in $matching) {
        if (-not $p.HasExited) {
            Stop-Process -Id $p.Id -Force
        }
    }
    $killDeadline = [DateTime]::UtcNow.AddSeconds(3)
    while ([DateTime]::UtcNow -lt $killDeadline) {
        $alive = @($matching | Where-Object { -not $_.HasExited })
        if ($alive.Count -eq 0) { return $true }
        Start-Sleep -Milliseconds 100
    }
    throw "Failed to stop running Kimpor's Dock ($dockExe)."
}

function Update-DockPin([string]$filesExe, [switch]$Restore) {
    $cfgPath = Join-Path $env:APPDATA 'KimporsDock\config.ini'
    if (-not (Test-Path -LiteralPath $cfgPath)) { return }
    $explorerLnk = Join-Path $env:APPDATA 'Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar\File Explorer.lnk'
    $lines = [System.Collections.Generic.List[string]]::new()
    $raw = [System.IO.File]::ReadAllLines($cfgPath, [System.Text.Encoding]::UTF8)
    $replaced = $false
    foreach ($line in $raw) {
        if (-not $Restore) {
            if ($line.StartsWith('files=')) {
                $cur = $line.Substring(6)
                if (Test-FilesExecutable $cur) {
                    $lines.Add("files=$filesExe")
                    continue
                }
            }
            if ($line -match '^pin=.*\\File Explorer\.lnk$' -or $line -ieq "pin=$filesExe" -or ($line.StartsWith('pin=') -and (Test-FilesExecutable $line.Substring(4)))) {
                if (-not $replaced) {
                    $lines.Add("pin=$filesExe")
                    $replaced = $true
                }
                continue
            }
            $lines.Add($line)
        } else {
            if ($line -ieq "pin=$filesExe" -or ($line.StartsWith('pin=') -and (Test-FilesExecutable $line.Substring(4)))) {
                if (-not $replaced -and (Test-Path -LiteralPath $explorerLnk)) {
                    $lines.Add("pin=$explorerLnk")
                    $replaced = $true
                }
                continue
            }
            $lines.Add($line)
        }
    }
    if (-not $Restore -and -not $replaced) {
        $insertAt = 0
        for ($i = 0; $i -lt $lines.Count; $i++) {
            if ($lines[$i].StartsWith('pin=')) { $insertAt = $i; break }
            $insertAt = $i + 1
        }
        $lines.Insert($insertAt, "pin=$filesExe")
    }
    [System.IO.File]::WriteAllLines($cfgPath, $lines, $utf8NoBom)
}

function Update-UserShortcuts([string]$oldExe, [string]$newExe) {
    $dirs = @(
        (Join-Path $env:APPDATA 'Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar'),
        (Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs'),
        [Environment]::GetFolderPath('Desktop')
    )
    $shell = New-Object -ComObject WScript.Shell
    try {
        foreach ($d in $dirs) {
            if (-not $d -or -not (Test-Path -LiteralPath $d)) { continue }
            foreach ($file in Get-ChildItem -LiteralPath $d -Filter '*.lnk' -Recurse -ErrorAction SilentlyContinue) {
                try {
                    $lnk = $shell.CreateShortcut($file.FullName)
                    if ($lnk.TargetPath -ieq $oldExe) {
                        $lnk.TargetPath = $newExe
                        $lnk.WorkingDirectory = Split-Path -Parent $newExe
                        $lnk.Save()
                    }
                } catch {}
            }
        }
    } finally {
        [Runtime.InteropServices.Marshal]::FinalReleaseComObject($shell) | Out-Null
    }
}

function Copy-FileWithRetry([string]$src, [string]$dst) {
    $deadline = [DateTime]::UtcNow.AddSeconds(5)
    while ($true) {
        try {
            Copy-Item -LiteralPath $src -Destination $dst -Force
            return
        } catch [System.IO.IOException] {
            if ([DateTime]::UtcNow -ge $deadline) { throw }
            Start-Sleep -Milliseconds 150
        }
    }
}

$InstallDir = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($InstallDir)
$dockInstalled = Join-Path $InstallDir 'kimpors-dock.exe'
$filesInstalled = Join-Path $InstallDir 'kimporfiles.exe'
$legacyFilesInstalled = Join-Path $InstallDir 'kimpors-files.exe'

if ($RestoreExplorer) {
    $dockWasRunning = Stop-InstalledDock $dockInstalled
    try {
        foreach ($verb in @('Folder\shell\open', 'Folder\shell\explore', "$winEClsid\shell\opennewwindow")) {
            Remove-OurVerb $verb
        }
        foreach ($entry in $shellClassVerbs) {
            Remove-OurVerb "$($entry.Clsid)\shell\open"
        }
        Restore-FolderHandlers
        foreach ($verb in $archiveVerbs) {
            Remove-OurVerb $verb
        }
        Remove-OurDialogRegistration
        # Remove archive capabilities & ProgID (preserving all other apps' values)
        Remove-RegTree $hkcu "$classesRel\$progId"
        foreach ($ext in $archiveExts) {
            Remove-RegValue $hkcu "$classesRel\$ext\OpenWithProgids" $progId
        }
        Remove-RegTree $hkcu "$softwareRel\$appName"
        Remove-RegValue $hkcu "$softwareRel\RegisteredApplications" $appName

        Update-DockPin -filesExe $filesInstalled -Restore
    } finally {
        if ($dockWasRunning -and (Test-Path -LiteralPath $dockInstalled)) {
            Start-Process -FilePath $dockInstalled
        }
    }
    Write-Host 'Restored Windows File Explorer as default file manager.'
    exit 0
}

# --- Enable Kimpor's Files as default file manager ---
$distDir = Join-Path $PSScriptRoot 'dist'
$bundleDir = Join-Path $PSScriptRoot 'target\bundle'
$bundleDock = Join-Path $bundleDir 'kimpors-dock.exe'
$distFiles = Join-Path $distDir 'kimporfiles.exe'
if ((-not (Test-Path -LiteralPath $bundleDock -PathType Leaf)) -or (-not (Test-Path -LiteralPath $distFiles -PathType Leaf))) {
    throw "Missing build output. Run .\build-bundle.ps1 first."
}

# Never force-kill an active Kimpor's Files window that might have in-progress file operations.
$runningFiles = @(Get-Process -Name 'kimporfiles', 'kimpors-files' -ErrorAction SilentlyContinue | Where-Object {
    try { $_.Path -ieq $filesInstalled -or $_.Path -ieq $legacyFilesInstalled } catch { $false }
})
if ($runningFiles.Count -gt 0) {
    foreach ($p in $runningFiles) { $p.CloseMainWindow() | Out-Null }
    $deadline = [DateTime]::UtcNow.AddSeconds(5)
    while ([DateTime]::UtcNow -lt $deadline) {
        if (@($runningFiles | Where-Object { -not $_.HasExited }).Count -eq 0) { break }
        Start-Sleep -Milliseconds 100
    }
    if (@($runningFiles | Where-Object { -not $_.HasExited }).Count -gt 0) {
        throw "Kimpor's Files is still running in $InstallDir. Close its windows and re-run."
    }
}

New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
$dockWasRunning = Stop-InstalledDock $dockInstalled
try {
    Copy-FileWithRetry $bundleDock $dockInstalled
    Copy-FileWithRetry $distFiles $filesInstalled
    foreach ($stale in @($legacyFilesInstalled, (Join-Path $InstallDir 'LICENSE-rustyfiles.txt'))) {
        if (Test-Path -LiteralPath $stale) {
            Remove-Item -LiteralPath $stale -Force -ErrorAction SilentlyContinue
        }
    }
    $sourceDir = Join-Path $PSScriptRoot 'files'
    foreach ($extra in @('LICENSE', 'THIRD-PARTY-NOTICES.md')) {
        Copy-FileWithRetry (Join-Path $sourceDir $extra) (Join-Path $InstallDir $extra)
    }
    $srcDialog = Join-Path $bundleDir $dialogName
    $dstDialog = Join-Path $InstallDir $dialogName
    if (Test-Path -LiteralPath $srcDialog) {
        Copy-FileWithRetry $srcDialog $dstDialog
    } else {
        Remove-OurDialogRegistration
        if (Test-Path -LiteralPath $dstDialog) {
            Remove-Item -LiteralPath $dstDialog -Force -ErrorAction SilentlyContinue
        }
    }

    $openCmd = "`"$filesInstalled`" `"%1`""
    Set-CommandVerb 'Folder\shell\open\command' $openCmd
    Set-CommandVerb 'Folder\shell\explore\command' $openCmd

    # Safely fill Directory\shell\open only if unused (or already owned by our AutoDirectory),
    # matching rf_win::default_fm::add_directory_open without overwriting another handler.
    $dirShellRel = "$classesRel\Directory\shell"
    $existingDefault = [string](Get-RegValue $hkcu $dirShellRel '')
    $canClaimDir = ([string]::IsNullOrEmpty($existingDefault) -or ($existingDefault -ieq 'open'))
    if ($canClaimDir) {
        $dirOpenKey = $hkcu.OpenSubKey("$dirShellRel\open", $false)
        if ($dirOpenKey) {
            $dirOpenKey.Dispose()
            $autoSaved = Get-RegValue $hkcu $backupRel 'AutoDirectory'
            $curDirOpen = Get-VerbCommand 'Directory\shell\open'
            $canClaimDir = ($null -ne $autoSaved) -and ($curDirOpen -ceq $autoSaved)
        } else {
            $lmDir = $hklm.OpenSubKey($dirShellRel, $false)
            if ($lmDir) {
                try {
                    $lmVerb = [string]$lmDir.GetValue('', '')
                    $lmOpen = $lmDir.OpenSubKey('open', $false)
                    if ($lmOpen) {
                        $lmOpen.Dispose()
                        $canClaimDir = $false
                    } elseif ($lmVerb -notin @('', 'none', 'open')) {
                        $canClaimDir = $false
                    }
                } finally {
                    $lmDir.Dispose()
                }
            }
        }
    }
    if ($canClaimDir) {
        if ($null -eq (Get-RegValue $hkcu $backupRel 'Saved')) {
            Set-RegValue $hkcu $backupRel 'ShellDefault' $existingDefault
            Set-RegValue $hkcu $backupRel 'OpenCommand' ''
            Set-RegValue $hkcu $backupRel 'Saved' '1'
        }
        Set-RegValue $hkcu $backupRel 'AutoDirectory' $openCmd
        Set-RegValue $hkcu "$dirShellRel\open\command" '' $openCmd
        Set-RegValue $hkcu $dirShellRel '' 'open'
    }

    # Win+E CLSID + This PC + Recycle Bin
    Set-CommandVerb "$winEClsid\shell\opennewwindow\command" "`"$filesInstalled`""
    foreach ($entry in $shellClassVerbs) {
        Set-CommandVerb "$($entry.Clsid)\shell\open\command" "`"$filesInstalled`" `"$($entry.Target)`""
    }
    foreach ($verb in $archiveVerbs) {
        Remove-OurVerb $verb
    }

    # Register archive app capabilities (preserving all existing values in RegisteredApplications and OpenWithProgids)
    Set-RegValue $hkcu "$classesRel\$progId" '' 'Compressed archive'
    $defaultIconRel = "$classesRel\$progId\DefaultIcon"
    $defaultIcon = Get-IconFile ([Environment]::ExpandEnvironmentVariables([string](Get-RegValue $hkcu $defaultIconRel '')))
    if (-not $defaultIcon -or ($defaultIcon -match '^(?:[A-Za-z]:[\\/]|[\\/]{2})' -and -not (Test-Path -LiteralPath $defaultIcon))) {
        Set-RegValue $hkcu $defaultIconRel '' '%SystemRoot%\system32\zipfldr.dll' ([Microsoft.Win32.RegistryValueKind]::ExpandString)
    }
    Remove-RegTree $hkcu "$classesRel\$progId\shell"
    Set-RegValue $hkcu "$classesRel\$progId\shell\open\command" '' $openCmd
    $applicationRel = "$classesRel\$progId\Application"
    Set-RegValue $hkcu $applicationRel 'ApplicationName' "Kimpor's Files"
    $chosenIcon = Get-IconFile ([string](Get-RegValue $hkcu $applicationRel 'ApplicationIcon'))
    if (-not $chosenIcon -or (Test-FilesExecutable $chosenIcon) -or -not (Test-Path -LiteralPath $chosenIcon)) {
        Set-RegValue $hkcu $applicationRel 'ApplicationIcon' "`"$filesInstalled`",0"
    }
    Set-RegValue $hkcu $applicationRel 'ApplicationCompany' "Kimpor's Dock"
    foreach ($ext in $archiveExts) {
        Set-RegValue $hkcu "$classesRel\$ext\OpenWithProgids" $progId ''
    }
    $capsRel = "$softwareRel\$appName\Capabilities"
    Set-RegValue $hkcu $capsRel 'ApplicationName' "Kimpor's Files"
    Set-RegValue $hkcu $capsRel 'ApplicationDescription' 'Fast native file manager'
    foreach ($ext in $archiveExts) {
        Set-RegValue $hkcu "$capsRel\FileAssociations" $ext $progId
    }
    Set-RegValue $hkcu "$softwareRel\RegisteredApplications" $appName $capsRel

    $runRel = 'Software\Microsoft\Windows\CurrentVersion\Run'
    $runVal = [string](Get-RegValue $hkcu $runRel $appName)
    $runExe = Get-CommandProgram $runVal
    if ($runExe -and (Test-FilesExecutable $runExe)) {
        $tail = if ($runVal.Trim().StartsWith('"')) {
            $idx = $runVal.IndexOf('"', $runVal.IndexOf('"') + 1)
            if ($idx -ge 0) { $runVal.Substring($idx + 1) } else { '' }
        } else {
            $parts = $runVal.Trim() -split ' ', 2
            if ($parts.Count -gt 1) { ' ' + $parts[1] } else { '' }
        }
        Set-RegValue $hkcu $runRel $appName "`"$filesInstalled`"$tail"
    }

    Update-UserShortcuts $legacyFilesInstalled $filesInstalled
    Update-DockPin -filesExe $filesInstalled
} finally {
    if ($dockWasRunning -and (Test-Path -LiteralPath $dockInstalled)) {
        Start-Process -FilePath $dockInstalled
    }
}

Write-Host "Kimpor's Files installed and set as your default file manager ($filesInstalled)."
Write-Host "To restore Windows File Explorer anytime, run: .\set-default-files.ps1 -RestoreExplorer"
