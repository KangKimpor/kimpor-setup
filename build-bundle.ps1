param(
    [ValidateSet('x86_64-pc-windows-msvc', 'aarch64-pc-windows-msvc')]
    [string]$Target = 'x86_64-pc-windows-msvc'
)

$ErrorActionPreference = 'Stop'
Push-Location $PSScriptRoot
try {
    cargo build --locked --release --target $Target --target-dir target
    if ($LASTEXITCODE) { throw 'Build failed' }
    New-Item -ItemType Directory -Path dist -Force | Out-Null
    foreach ($name in 'kimpors-dock', 'kimpor-shell', 'kimpor-guard') {
        Copy-Item -LiteralPath "target\$Target\release\$name.exe" -Destination dist
    }
    Copy-Item -LiteralPath shell\install.ps1 -Destination dist
    # The file manager is part of kimpors-dock.exe; this shortcut opens it by double-click.
    $dock = Join-Path $PSScriptRoot 'dist\kimpors-dock.exe'
    $link = (New-Object -ComObject WScript.Shell).CreateShortcut((Join-Path $PSScriptRoot 'dist\Kimpor Explorer.lnk'))
    $link.TargetPath = $dock
    $link.Arguments = '--explorer'
    $link.IconLocation = "$dock,1"
    $link.Save()
} finally {
    Pop-Location
}
