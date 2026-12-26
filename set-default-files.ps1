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
$backupRel = "$softwareRel\$appName\FolderHandlerBackup"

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

function Test-OurCommand([string]$cmd, [string]$expectedExe) {
    if ([string]::IsNullOrWhiteSpace($cmd)) { return $false }
    $s = $cmd.Trim()
    $exe = if ($s.StartsWith('"')) { ($s.Substring(1) -split '"', 2)[0] } else { ($s -split '\s+', 2)[0] }
    if ([string]::IsNullOrWhiteSpace($exe)) { return $false }
    return ($exe -ieq $expectedExe)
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
            if ($line -match '^pin=.*\\File Explorer\.lnk$' -or $line -ieq "pin=$filesExe") {
                if (-not $replaced) {
                    $lines.Add("pin=$filesExe")
                    $replaced = $true
                }
                continue
            }
            $lines.Add($line)
        } else {
            if ($line -ieq "pin=$filesExe") {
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

$dockInstalled = Join-Path $InstallDir 'kimpors-dock.exe'
$filesInstalled = Join-Path $InstallDir 'kimpors-files.exe'

if ($RestoreExplorer) {
    $dockWasRunning = Stop-InstalledDock $dockInstalled
    try {
        # Remove only verbs owned by this installation's kimpors-files.exe
        foreach ($verb in @('Folder\shell\open', 'Folder\shell\explore', "$winEClsid\shell\opennewwindow")) {
            if (Test-OurCommand (Get-VerbCommand $verb) $filesInstalled) {
                Remove-RegTree $hkcu "$classesRel\$verb"
            }
        }
        foreach ($entry in $shellClassVerbs) {
            $v = "$($entry.Clsid)\shell\open"
            if (Test-OurCommand (Get-VerbCommand $v) $filesInstalled) {
                Remove-RegTree $hkcu "$classesRel\$v"
            }
        }
        # Restore Directory\shell backup if we saved one and still own Directory\shell\open
        $saved = Get-RegValue $hkcu $backupRel 'Saved'
        if ($saved -eq '1' -and (Test-OurCommand (Get-VerbCommand 'Directory\shell\open') $filesInstalled)) {
            $prevOpen = Get-RegValue $hkcu $backupRel 'OpenCommand'
            $prevDefault = Get-RegValue $hkcu $backupRel 'ShellDefault'
            if ([string]::IsNullOrEmpty($prevOpen)) {
                Remove-RegTree $hkcu "$classesRel\Directory\shell\open"
            } else {
                Set-RegValue $hkcu "$classesRel\Directory\shell\open\command" '' $prevOpen
                Remove-RegValue $hkcu "$classesRel\Directory\shell\open\command" 'DelegateExecute'
            }
            if ([string]::IsNullOrEmpty($prevDefault)) {
                Remove-RegValue $hkcu "$classesRel\Directory\shell" ''
            } else {
                Set-RegValue $hkcu "$classesRel\Directory\shell" '' $prevDefault
            }
        }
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
$distDock = Join-Path $distDir 'kimpors-dock.exe'
$distFiles = Join-Path $distDir 'kimpors-files.exe'
if ((-not (Test-Path -LiteralPath $distDock)) -or (-not (Test-Path -LiteralPath $distFiles))) {
    throw "Missing dist binaries. Run .\build-bundle.ps1 first."
}

# Never force-kill an active Kimpor's Files window that might have in-progress file operations.
$runningFiles = @(Get-Process -Name 'kimpors-files' -ErrorAction SilentlyContinue | Where-Object {
    try { $_.Path -ieq $filesInstalled } catch { $false }
})
if ($runningFiles.Count -gt 0) {
    foreach ($p in $runningFiles) { $p.CloseMainWindow() | Out-Null }
    $deadline = [DateTime]::UtcNow.AddSeconds(5)
    while ([DateTime]::UtcNow -lt $deadline) {
        if (@($runningFiles | Where-Object { -not $_.HasExited }).Count -eq 0) { break }
        Start-Sleep -Milliseconds 100
    }
    if (@($runningFiles | Where-Object { -not $_.HasExited }).Count -gt 0) {
        throw "Kimpor's Files is still running ($filesInstalled). Close its windows and re-run."
    }
}

New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
$dockWasRunning = Stop-InstalledDock $dockInstalled
try {
    Copy-FileWithRetry $distDock $dockInstalled
    Copy-FileWithRetry $distFiles $filesInstalled
    foreach ($extra in @('LICENSE-rustyfiles.txt', 'THIRD-PARTY-NOTICES.md')) {
        $srcExtra = Join-Path $distDir $extra
        if (Test-Path -LiteralPath $srcExtra) {
            Copy-FileWithRetry $srcExtra (Join-Path $InstallDir $extra)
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
    $dirOpenKey = $hkcu.OpenSubKey("$dirShellRel\open", $false)
    if ($canClaimDir -and $dirOpenKey) {
        $dirOpenKey.Dispose()
        $autoSaved = Get-RegValue $hkcu $backupRel 'AutoDirectory'
        $curDirOpen = Get-VerbCommand 'Directory\shell\open'
        $canClaimDir = ($null -ne $autoSaved) -and ($curDirOpen -eq $autoSaved)
    } elseif ($canClaimDir) {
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
    if ($canClaimDir) {
        $existingOpen = [string](Get-VerbCommand 'Directory\shell\open')
        if ((Get-RegValue $hkcu $backupRel 'Saved') -ne '1') {
            Set-RegValue $hkcu $backupRel 'ShellDefault' $existingDefault
            Set-RegValue $hkcu $backupRel 'OpenCommand' $existingOpen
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

    # Register archive app capabilities (preserving all existing values in RegisteredApplications and OpenWithProgids)
    Set-RegValue $hkcu "$classesRel\$progId" '' 'Compressed archive'
    Set-RegValue $hkcu "$classesRel\$progId\DefaultIcon" '' '%SystemRoot%\system32\zipfldr.dll' ([Microsoft.Win32.RegistryValueKind]::ExpandString)
    Remove-RegTree $hkcu "$classesRel\$progId\shell"
    Set-RegValue $hkcu "$classesRel\$progId\shell\open\command" '' $openCmd
    Set-RegValue $hkcu "$classesRel\$progId\Application" 'ApplicationName' "Kimpor's Files"
    Set-RegValue $hkcu "$classesRel\$progId\Application" 'ApplicationIcon' "`"$filesInstalled`",0"
    Set-RegValue $hkcu "$classesRel\$progId\Application" 'ApplicationCompany' "Kimpor's Dock"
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

    Update-DockPin -filesExe $filesInstalled
} finally {
    if (Test-Path -LiteralPath $dockInstalled) {
        Start-Process -FilePath $dockInstalled
    }
}

Write-Host "Kimpor's Files installed and set as your default file manager ($filesInstalled)."
Write-Host "To restore Windows File Explorer anytime, run: .\set-default-files.ps1 -RestoreExplorer"
