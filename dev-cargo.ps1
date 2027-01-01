# dev-cargo.ps1 files|dock <cargo arguments...>     e.g.  .\dev-cargo.ps1 files test -p rf-win --lib
# Everyday builds and tests: one at a time on this PC, at low priority, and as little built twice as possible.
# Every checkout has a build folder of its own, so what it built stays valid while another checkout builds.
# KIMPOR_BUILD_STORE (optional): the path of a checkout that has been built already. Its outside libraries are then used here too, through links.
$In = $args[0]; if ($In -ne 'files' -and $In -ne 'dock') { throw 'first argument: files or dock' }
$Rest = @($args | Select-Object -Skip 1)
if (-not $Rest) { throw 'second argument: what cargo should do, for example check or test' }
# A finished version takes many minutes and everybody else waits for it: build-bundle.ps1 makes those.
if ($Rest -contains '--release' -and -not $env:KIMPOR_ALLOW_RELEASE) { throw 'No release builds here: use build-bundle.ps1.' }
$triple = 'x86_64-pc-windows-msvc'
$root = $PSScriptRoot
$store = if ($env:KIMPOR_BUILD_STORE) { [IO.Path]::GetFullPath($env:KIMPOR_BUILD_STORE) } else { $root }
$env:Path = "$HOME\.cargo\bin;$env:Path"
if (-not $env:CARGO_BUILD_JOBS) { $env:CARGO_BUILD_JOBS = '6' }
# Files carries these three inside; a debug build takes the ones built last.
foreach ($part in @(
        @('KIMPOR_DOCK_BINARY', "target\$triple\release\kimpors-dock.exe"),
        @('KIMPOR_GUARD_BINARY', 'files\target\guard\kimpors-shellguard.exe'),
        @('KIMPOR_DIALOG_BINARY', "files\target\$triple\release\rustyfiles_dialog.dll"))) {
    if ([Environment]::GetEnvironmentVariable($part[0])) { continue }
    $built = Join-Path $store $part[1]
    if (Test-Path -LiteralPath $built) { [Environment]::SetEnvironmentVariable($part[0], $built) }
}
$sub = if ($In -eq 'files') { 'files\target' } else { 'target' }
$env:CARGO_TARGET_DIR = "$root\$sub"
(Get-Process -Id $PID).PriorityClass = 'BelowNormal'
$asked = Get-Date
$lock = New-Object System.Threading.Mutex($false, 'Local\kimpor-one-build')
try { [void]$lock.WaitOne() } catch [System.Threading.AbandonedMutexException] {}
Push-Location $(if ($In -eq 'files') { "$root\files" } else { $root })
try {
    $waited = [int]((Get-Date) - $asked).TotalSeconds
    if ($root -ne $store) {
        foreach ($part in "$triple\debug\build", 'debug\build') {
            $theirs = "$store\$sub\$part"; $mine = "$root\$sub\$part"
            if (-not [IO.Directory]::Exists($theirs)) { continue }
            [void][IO.Directory]::CreateDirectory($mine)
            foreach ($d in [IO.Directory]::GetDirectories($theirs)) {
                $n = [IO.Path]::GetFileName($d)
                # The project's own parts differ from checkout to checkout: never shared.
                if ($n -like 'rf-*' -or $n -in 'rustdecoder', 'velopack', 'kimpors-dock' -or [IO.Directory]::Exists("$mine\$n")) { continue }
                [void](New-Item -ItemType Junction -Path "$mine\$n" -Target $d)
            }
        }
    }
    $start = Get-Date
    $cmd = $Rest[0]; $more = @($Rest | Select-Object -Skip 1)
    & cargo $cmd --locked --target $triple @more
    $code = $LASTEXITCODE
    "dev-cargo: waited $waited s, worked $([int]((Get-Date) - $start).TotalSeconds) s"
} finally {
    Pop-Location
    $lock.ReleaseMutex()
}
exit $code
