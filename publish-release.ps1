<#
Publishes dist\kimporfiles.exe as a new version in the public downloads repository. Every installed copy finds it there.
Run build-bundle.ps1 first. -DryRun checks everything and writes the update list without publishing.
#>
param(
    [Parameter(Mandatory)][string]$Notes,
    [string]$Repo = 'KangKimpor/kimpors-files-downloads',
    [switch]$DryRun
)

$ErrorActionPreference = 'Stop'
$exe = Join-Path $PSScriptRoot 'dist\kimporfiles.exe'
if (-not (Test-Path -LiteralPath $exe)) { throw 'Run build-bundle.ps1 first.' }
if (-not (Test-Path -LiteralPath $Notes)) { throw "The notes file is missing: $Notes" }

$version = (Select-String -LiteralPath (Join-Path $PSScriptRoot 'Cargo.toml') -Pattern '^version = "(\d+\.\d+\.\d+)"$' | Select-Object -First 1).Matches.Groups[1].Value
if (-not $version) { throw 'Cargo.toml names no version.' }
# A program that says an older version than its release would be offered again and again.
$info = (Get-Item -LiteralPath $exe).VersionInfo
$built = '{0}.{1}.{2}' -f $info.FileMajorPart, $info.FileMinorPart, $info.FileBuildPart
if ($built -ne $version) { throw "dist\kimporfiles.exe is version $built, Cargo.toml says $version. Build again." }

git -C $PSScriptRoot diff --quiet HEAD
if ($LASTEXITCODE) { throw 'There are changes that are not committed.' }
$commit = git -C $PSScriptRoot log -1 --format=%ct
if ([DateTimeOffset]::FromUnixTimeSeconds([long]$commit) -gt [DateTimeOffset](Get-Item -LiteralPath $exe).LastWriteTimeUtc) {
    throw 'dist\kimporfiles.exe is older than the last commit. Build again.'
}

$list = Join-Path $PSScriptRoot 'target\bundle\latest.json'
$feed = [ordered]@{
    version = $version
    sha256  = (Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash.ToLowerInvariant()
    size    = (Get-Item -LiteralPath $exe).Length
} | ConvertTo-Json
# (not Set-Content: the PowerShell that comes with Windows has no UTF-8 without a mark at the start)
[IO.File]::WriteAllText($list, $feed)
Get-Content -LiteralPath $list
if ($DryRun) { return }

# gh publishes the release only once both files are there.
gh release create "v$version" $exe $list --repo $Repo --title "Kimpor's Files $version" --notes-file $Notes --latest
if ($LASTEXITCODE) { throw 'The release was not published.' }
