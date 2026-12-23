param([string]$OutputDirectory, [switch]$SignFeed, [switch]$SignPublisher)
$ErrorActionPreference='Stop'
$repo=(Resolve-Path -LiteralPath "$PSScriptRoot\..\..\..").Path
$manifest="$repo\clients\Cargo.toml"
$target="x86_64-pc-windows-msvc"
$oldFlags=$env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS
try {
    $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS='-C target-feature=+crt-static'
    $common=@('--locked','--release','--manifest-path',$manifest,'--target',$target,'-p','windive','--bin','WinDive')
    & "$PSScriptRoot/preflight.ps1" -Mode Release
    cargo build @common
    if ($LASTEXITCODE) {throw "WinDive build failed"}
    $metadata=cargo metadata --manifest-path $manifest --locked --format-version 1 --no-deps | ConvertFrom-Json
    $source=Join-Path $metadata.target_directory "$target\release\WinDive.exe"
    $version=(Get-Item -LiteralPath $source).VersionInfo.ProductVersion
    if ($version -cnotmatch '^\d+\.\d+\.\d+(-rc\d+)?$') {throw "Required Windows resources missing"}
    $packageVersion=($metadata.packages | Where-Object name -eq 'windive').version
    $appSource=[IO.File]::ReadAllText("$PSScriptRoot\..\src\windive\main.rs")
    if ($version -cne $packageVersion -or $appSource -cnotmatch '(?m)^[ \t]*pub const VERSION: &str = env!\("CARGO_PKG_VERSION"\);[ \t]*\r?$') {
        throw 'WinDive version mismatch between Cargo, the update client and Windows resources.'
    }
    if (!$OutputDirectory) {$OutputDirectory="$PSScriptRoot\out\WinDive-$version"}
    $folder=(New-Item -ItemType Directory -Path $OutputDirectory -Force).FullName
    $exe=Join-Path $folder 'WinDive.exe'
    Copy-Item -LiteralPath $source -Destination $exe -Force
    # Authenticode and the update feed protect different things. Sign the final
    # executable first, so the feed authenticates exactly what Windows runs.
    if ($SignPublisher) {
        $certs = @(Get-ChildItem Cert:\CurrentUser\My, Cert:\LocalMachine\My -CodeSigningCert |
            Where-Object { $_.HasPrivateKey -and $_.Verify() -and $_.Subject -ne $_.Issuer } |
            Sort-Object Thumbprint -Unique)
        if ($certs.Count -ne 1) { throw 'Select one trusted code signing identity on the build host.' }
        $signature = Set-AuthenticodeSignature -LiteralPath $exe -Certificate $certs[0] -HashAlgorithm SHA256 -TimestampServer 'http://timestamp.digicert.com'
        if ($signature.Status -ne 'Valid' -or !$signature.TimeStamperCertificate -or
            (Get-AuthenticodeSignature -LiteralPath $exe).Status -ne 'Valid') { throw 'Publisher signature verification failed.' }
    }
    $run=Start-Process -FilePath $exe -ArgumentList '--self-test' -WindowStyle Hidden -Wait -PassThru
    if ($run.ExitCode) {throw 'WinDive offline self-test failed'}
    Get-FileHash -LiteralPath $exe -Algorithm SHA256
    if ($SignFeed) {& "$PSScriptRoot\sign-portable.ps1" -OutputDirectory $folder}
}finally{
    $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS=$oldFlags
}
