param([string]$OutputDirectory, [switch]$SignFeed)
$ErrorActionPreference='Stop'
$repo=(Resolve-Path -LiteralPath "$PSScriptRoot\..\..\..").Path
$manifest="$repo\clients\Cargo.toml"
$target="x86_64-pc-windows-msvc"
$oldFlags=$env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS
try {
    $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS='-C target-feature=+crt-static'
    $common=@('--locked','--release','--manifest-path',$manifest,'--target',$target,'-p','freefall-windows','--bin','WinDive')
    cargo test @common
    if ($LASTEXITCODE) {throw "WinDive tests failed"}
    cargo build @common
    if ($LASTEXITCODE) {throw "WinDive build failed"}
    $metadata=cargo metadata --manifest-path $manifest --locked --format-version 1 --no-deps | ConvertFrom-Json
    $source=Join-Path $metadata.target_directory "$target\release\WinDive.exe"
    $version=(Get-Item -LiteralPath $source).VersionInfo.ProductVersion
    if ($version -cnotmatch '^\d+\.\d+\.\d+(-rc\d+)?$') {throw "Required Windows resources missing"}
    if (!$OutputDirectory) {$OutputDirectory="$PSScriptRoot\out\WinDive-$version"}
    $folder=(New-Item -ItemType Directory -Path $OutputDirectory -Force).FullName
    $exe=Join-Path $folder 'WinDive.exe'
    Copy-Item -LiteralPath $source -Destination $exe -Force
    $run=Start-Process -FilePath $exe -ArgumentList '--self-test' -WindowStyle Hidden -Wait -PassThru
    if ($run.ExitCode) {throw 'WinDive offline self-test failed'}
    Get-FileHash -LiteralPath $exe -Algorithm SHA256
    if ($SignFeed) {& "$PSScriptRoot\sign-portable.ps1" -OutputDirectory $folder}
}finally{
    $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS=$oldFlags
}
