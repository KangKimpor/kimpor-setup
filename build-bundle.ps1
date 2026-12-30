param(
    [ValidateSet('x86_64-pc-windows-msvc', 'aarch64-pc-windows-msvc')]
    [string]$Target = 'x86_64-pc-windows-msvc',
    [switch]$Fast,
    [switch]$NoDialogs
)

$ErrorActionPreference = 'Stop'
$profileName = if ($Fast) { 'fast' } else { 'release' }

function Copy-BundleFile([string]$src, [string]$dst) {
    try {
        Copy-Item -LiteralPath $src -Destination $dst -Force
    } catch [System.IO.IOException] {
        if (-not (Test-Path -LiteralPath $dst)) { throw }
        $old = "$dst.running-old"
        if (Test-Path -LiteralPath $old) {
            try { Remove-Item -LiteralPath $old -Force } catch { $old = "$dst.running-$(Get-Date -Format 'yyyyMMddHHmmss').old" }
        }
        Move-Item -LiteralPath $dst -Destination $old -Force
        Copy-Item -LiteralPath $src -Destination $dst -Force
    }
}

Push-Location $PSScriptRoot
try {
    cargo build --locked --release --target $Target --target-dir target
    if ($LASTEXITCODE) { throw 'Dock build failed' }
    # Cargo only reads the Files workspace's .cargo/config.toml from inside it.
    Push-Location files
    try {
        cargo build --locked --profile $profileName --target $Target --target-dir target -p rf-app --bin rustyfiles
        if ($LASTEXITCODE) { throw 'Files build failed' }
        if (-not $NoDialogs) {
            cargo build --locked --profile $profileName --target $Target --target-dir target -p rf-dialog --lib
            if ($LASTEXITCODE) { throw 'File dialog build failed' }
        }
    } finally {
        Pop-Location
    }
    New-Item -ItemType Directory -Path dist -Force | Out-Null
    Copy-BundleFile "target\$Target\release\kimpors-dock.exe" 'dist\kimpors-dock.exe'
    Copy-BundleFile "files\target\$Target\$profileName\rustyfiles.exe" 'dist\kimpors-files.exe'
    $dialog = 'dist\kimpors_files_dialog.dll'
    if (-not $NoDialogs) {
        Copy-BundleFile "files\target\$Target\$profileName\rustyfiles_dialog.dll" $dialog
    } elseif (Test-Path -LiteralPath $dialog) {
        Remove-Item -LiteralPath $dialog -Force
    }
    Copy-BundleFile 'files\LICENSE' 'dist\LICENSE-rustyfiles.txt'
    Copy-BundleFile 'files\THIRD-PARTY-NOTICES.md' 'dist\THIRD-PARTY-NOTICES.md'
} finally {
    Pop-Location
}
