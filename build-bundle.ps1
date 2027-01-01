param(
    [ValidateSet('x86_64-pc-windows-msvc', 'aarch64-pc-windows-msvc')]
    [string]$Target = 'x86_64-pc-windows-msvc',
    [switch]$Fast,
    [switch]$NoDialogs
)

$ErrorActionPreference = 'Stop'
$profileName = if ($Fast) { 'fast' } else { 'release' }

function Copy-BundleFile([string]$src, [string]$dst, [string]$backupDir) {
    try {
        Copy-Item -LiteralPath $src -Destination $dst -Force
    } catch [System.IO.IOException] {
        if (-not (Test-Path -LiteralPath $dst)) { throw }
        if (-not $backupDir) { $backupDir = Split-Path -Parent $dst }
        $old = Join-Path $backupDir "$(Split-Path -Leaf $dst).running-$([Guid]::NewGuid()).old"
        Move-Item -LiteralPath $dst -Destination $old -Force
        try {
            Copy-Item -LiteralPath $src -Destination $dst -Force
        } catch {
            Move-Item -LiteralPath $old -Destination $dst -Force
            throw
        }
    }
}

function Remove-DistItem([IO.FileSystemInfo]$item, [string]$backupDir) {
    if ($item -is [IO.DirectoryInfo]) {
        if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
            [IO.Directory]::Delete($item.FullName)
            return
        }
        foreach ($child in Get-ChildItem -LiteralPath $item.FullName -Force) {
            Remove-DistItem $child $backupDir
        }
    }
    try {
        Remove-Item -LiteralPath $item.FullName -Force
    } catch [System.IO.IOException] {
        if ($item -isnot [IO.FileInfo]) { throw }
        $old = Join-Path $backupDir "dist-$([Guid]::NewGuid()).old"
        Move-Item -LiteralPath $item.FullName -Destination $old
    }
}

Push-Location $PSScriptRoot
try {
    $distDir = Join-Path $PSScriptRoot 'dist'
    $distExe = Join-Path $distDir 'kimporfiles.exe'
    foreach ($path in @($distDir, $distExe)) {
        $item = Get-Item -LiteralPath $path -Force -ErrorAction SilentlyContinue
        if ($item -and ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            throw "The build output path is a link: $path"
        }
    }
    if (Test-Path -LiteralPath $distExe -PathType Container) {
        throw "Expected an executable file at $distExe."
    }
    $bundleDir = Join-Path $PSScriptRoot 'target\bundle'
    $dockExe = Join-Path $PSScriptRoot "target\$Target\release\kimpors-dock.exe"
    $dialogBuilt = Join-Path $PSScriptRoot "files\target\$Target\$profileName\rustyfiles_dialog.dll"
    cargo build --locked --release --target $Target --target-dir target
    if ($LASTEXITCODE) { throw 'Dock build failed' }
    # Cargo only reads the Files workspace's .cargo/config.toml from inside it.
    $previousDockBinary = $env:KIMPOR_DOCK_BINARY
    $previousDialogBinary = $env:KIMPOR_DIALOG_BINARY
    $previousGuardBinary = $env:KIMPOR_GUARD_BINARY
    Push-Location files
    try {
        $env:KIMPOR_DOCK_BINARY = $dockExe
        if (-not $NoDialogs) {
            cargo build --locked --profile $profileName --target $Target --target-dir target -p rf-dialog --lib
            if ($LASTEXITCODE) { throw 'File dialog build failed' }
            $env:KIMPOR_DIALOG_BINARY = $dialogBuilt
        } else {
            Remove-Item Env:KIMPOR_DIALOG_BINARY -ErrorAction SilentlyContinue
        }
        cargo build --locked --profile $profileName --target $Target --target-dir target -p rf-shellguard --bin kimpors-shellguard
        if ($LASTEXITCODE) { throw 'Shell guard build failed' }
        $env:KIMPOR_GUARD_BINARY = Join-Path $PSScriptRoot "files\target\$Target\$profileName\kimpors-shellguard.exe"
        cargo build --locked --profile $profileName --target $Target --target-dir target -p rf-app --bin rustyfiles
        if ($LASTEXITCODE) { throw 'Files build failed' }
    } finally {
        $env:KIMPOR_DOCK_BINARY = $previousDockBinary
        $env:KIMPOR_DIALOG_BINARY = $previousDialogBinary
        $env:KIMPOR_GUARD_BINARY = $previousGuardBinary
        Pop-Location
    }
    New-Item -ItemType Directory -Path $bundleDir -Force | Out-Null
    Copy-BundleFile $dockExe (Join-Path $bundleDir 'kimpors-dock.exe')
    $dialog = Join-Path $bundleDir 'kimpors_files_dialog.dll'
    if (-not $NoDialogs) {
        Copy-BundleFile $dialogBuilt $dialog
    } elseif (Test-Path -LiteralPath $dialog) {
        Remove-Item -LiteralPath $dialog -Force
    }

    New-Item -ItemType Directory -Path $distDir -Force | Out-Null
    Copy-BundleFile "files\target\$Target\$profileName\rustyfiles.exe" $distExe $bundleDir
    foreach ($item in Get-ChildItem -LiteralPath $distDir -Force) {
        if ($item.Name -ine 'kimporfiles.exe') {
            Remove-DistItem $item $bundleDir
        }
    }
} finally {
    Pop-Location
}
