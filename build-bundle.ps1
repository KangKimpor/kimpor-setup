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
    foreach ($name in 'kimpors-dock', 'kimpor-explorer', 'kimpor-shell', 'kimpor-guard') {
        Copy-Item -LiteralPath "target\$Target\release\$name.exe" -Destination dist
    }
    Copy-Item -LiteralPath shell\install.ps1 -Destination dist
} finally {
    Pop-Location
}
