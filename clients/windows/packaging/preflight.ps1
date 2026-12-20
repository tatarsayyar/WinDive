# No deletion, network access or changes to the user's persistent Cargo config.
[CmdletBinding()]
param([ValidateSet('Test','Release','CI')][string]$Mode='Test')
$ErrorActionPreference = 'Stop'
$manifest = Join-Path $PSScriptRoot '../../Cargo.toml'
$meta = cargo metadata --manifest-path $manifest --locked --format-version 1 --no-deps
if ($LASTEXITCODE) { throw 'Cargo metadata failed.' }
$target = ($meta | ConvertFrom-Json).target_directory
$drive = [IO.DriveInfo]::new([IO.Path]::GetPathRoot($target))
$profile = if ($Mode -eq 'Release') { 'x86_64-pc-windows-msvc/release' } else { 'debug' }
$warm = Test-Path -LiteralPath (Join-Path $target "$profile/WinDive.exe")
$budget = if ($Mode -eq 'CI') { 3GB } elseif ($warm) { 384MB } elseif ($Mode -eq 'Release') { 1024MB } else { 1152MB }
$free = $drive.AvailableFreeSpace
if ($free -lt $budget) {
    throw ("Cargo {0} on {1} has {2} MiB available. Allow {3} MiB including temporary link files. Choose an empty local CARGO_TARGET_DIR with enough space." -f $Mode,$drive.Name,[int]($free/1MB),[int]($budget/1MB))
}
if ($Mode -ne 'Release') {
    $env:CARGO_INCREMENTAL = '0'
    $env:CARGO_PROFILE_TEST_DEBUG = '0'
    $env:CARGO_PROFILE_DEV_DEBUG = '0'
}
Write-Host ("Cargo {0} has {1} MiB free on {2}" -f $Mode,[int]($free/1MB),$drive.Name)
