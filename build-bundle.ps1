param(
    [ValidateSet('x86_64-pc-windows-msvc', 'aarch64-pc-windows-msvc')]
    [string]$Target = 'x86_64-pc-windows-msvc',
    [switch]$Fast,
    [switch]$NoDialogs
)

$ErrorActionPreference = 'Stop'
$profileName = if ($Fast) { 'fast' } else { 'release' }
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
    Copy-Item -LiteralPath "target\$Target\release\kimpors-dock.exe" -Destination dist
    Copy-Item -LiteralPath "files\target\$Target\$profileName\rustyfiles.exe" -Destination dist\kimpors-files.exe
    $dialog = 'dist\kimpors_files_dialog.dll'
    if (-not $NoDialogs) {
        Copy-Item -LiteralPath "files\target\$Target\$profileName\rustyfiles_dialog.dll" -Destination $dialog -Force
    } elseif (Test-Path -LiteralPath $dialog) {
        Remove-Item -LiteralPath $dialog -Force
    }
    Copy-Item -LiteralPath files\LICENSE -Destination dist\LICENSE-rustyfiles.txt
    Copy-Item -LiteralPath files\THIRD-PARTY-NOTICES.md -Destination dist
} finally {
    Pop-Location
}
