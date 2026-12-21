#Requires -Version 7.3
[CmdletBinding(DefaultParameterSetName='Preview')]
param(
    [Parameter(Mandatory,ParameterSetName='Preview')][switch]$Preview,
    [Parameter(Mandatory,ParameterSetName='Store')][ValidatePattern('^[A-Za-z0-9.-]{3,50}$')][string]$IdentityName,
    [Parameter(Mandatory,ParameterSetName='Store')][ValidatePattern('^CN=.+')][string]$Publisher,
    [Parameter(Mandatory,ParameterSetName='Store')][ValidateNotNullOrEmpty()][string]$PublisherDisplayName
)
$ErrorActionPreference='Stop'
$root=(Resolve-Path "$PSScriptRoot/../../..").Path
$manifest="$root/clients/Cargo.toml"
$target='x86_64-pc-windows-msvc'
[xml]$xml=Get-Content -Raw -LiteralPath "$PSScriptRoot/store/AppxManifest.xml"
if ($PSCmdlet.ParameterSetName -eq 'Store') {
    if ($IdentityName -eq $xml.Package.Identity.Name -or $Publisher -eq $xml.Package.Identity.Publisher -or
        $PublisherDisplayName -eq $xml.Package.Properties.PublisherDisplayName) {throw 'Use the three exact Partner Center fields.'}
    $xml.Package.Identity.Name=$IdentityName
    $xml.Package.Identity.Publisher=$Publisher
    $xml.Package.Properties.PublisherDisplayName=$PublisherDisplayName
    $channel='Submission'
} elseif ($Preview) { $channel='Preview' } else {throw 'Choose a Preview or supply the Store identity.'}
$sdk=Get-ChildItem "$([Environment]::GetFolderPath('ProgramFilesX86'))\Windows Kits\10\bin\*\x64\makeappx.exe" |
    Sort-Object { [version]$_.Directory.Parent.Name } -Descending | Select-Object -First 1
if (!$sdk) {throw 'Install the Windows SDK with MakeAppx.'}
& "$PSScriptRoot/preflight.ps1" -Mode Release
$old=$env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS
try {
    $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS='-C target-feature=+crt-static'
    cargo build --manifest-path $manifest --locked --target $target --release -p freefall-windows --bin WinDive --features microsoft-store
    if ($LASTEXITCODE) {throw 'Store build failed'}
} finally {$env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS=$old}
$meta=cargo metadata --manifest-path $manifest --locked --format-version 1 --no-deps | ConvertFrom-Json
$source=Join-Path $meta.target_directory "$target/release/WinDive.exe"
$version=(Get-Item -LiteralPath $source).VersionInfo.ProductVersion
if ($version -cnotmatch '^\d+\.\d+\.\d+$' -or (Get-Item $source).Length -gt 15MB) {throw 'Invalid release or size'}
$xml.Package.Identity.Version="$version.0"
$dest=[IO.Directory]::CreateDirectory("$PSScriptRoot/out/Store-$version/$channel").FullName
$stage=[IO.Directory]::CreateTempSubdirectory('WinDive-MSIX-').FullName
try {
    $pack=[IO.Directory]::CreateDirectory("$stage/pack").FullName
    $assets=[IO.Directory]::CreateDirectory("$pack/Assets").FullName
    $exe=Join-Path $pack 'WinDive.exe'
    Copy-Item -LiteralPath $source -Destination $exe
    $kind=& $exe --distribution | Out-String
    if ($LASTEXITCODE -or $kind.Trim() -cne 'microsoft-store') {throw 'Wrong binary channel'}
    $self=Start-Process $exe -ArgumentList '--self-test' -PassThru -WindowStyle Hidden -Wait
    if ($self.ExitCode) {throw 'Store self-test failed'}
    $xml.Save("$pack/AppxManifest.xml")
    Copy-Item -LiteralPath "$root/LICENSE" -Destination "$pack/LICENSE.txt"
    Copy-Item -LiteralPath "$root/clients/windows/src/windive/notices.zip" -Destination "$pack/notices.zip"
    Add-Type -AssemblyName System.Drawing
    $icon=[Drawing.Icon]::new("$root/clients/windows/src/windive/windive.ico",256,256)
    $src=$icon.ToBitmap()
    try {
        foreach($item in @{StoreLogo=50;Square44x44Logo=44;Square150x150Logo=150}.GetEnumerator()) {
            $side=$item.Value
            $img=[Drawing.Bitmap]::new($side,$side)
            $g=[Drawing.Graphics]::FromImage($img)
            try {
                $g.InterpolationMode='HighQualityBicubic'
                $g.PixelOffsetMode='HighQuality'
                $g.DrawImage($src,0,0,$side,$side)
                $img.Save("$assets/$($item.Key).png",[Drawing.Imaging.ImageFormat]::Png)
            } finally {$g.Dispose();$img.Dispose()}
        }
    } finally {$src.Dispose();$icon.Dispose()}
    $file="WinDive-$version-x64-$channel.msix"
    & $sdk.FullName pack /d $pack /p "$stage/$file" /o | Out-Null
    if ($LASTEXITCODE) {throw 'MakeAppx rejected package'}
    & $sdk.FullName unpack /p "$stage/$file" /d "$stage/unpacked" /o | Out-Null
    if ($LASTEXITCODE) {throw 'MSIX unpack failed'}
    foreach($entry in Get-ChildItem -LiteralPath $pack -Recurse -File) {
        $rel=[IO.Path]::GetRelativePath($pack,$entry.FullName)
        if ((Get-FileHash -LiteralPath $entry.FullName).Hash -ne (Get-FileHash -LiteralPath "$stage/unpacked/$rel").Hash) {
            throw "MSIX content mismatch in $rel"
        }
    }
    Copy-Item -LiteralPath "$stage/$file" -Destination $dest -Force
    $hash=(Get-FileHash -LiteralPath "$dest/$file").Hash
    "$hash  $file" | Set-Content -LiteralPath "$dest/SHA256SUMS.txt" -Encoding utf8NoBOM
    Write-Host "$channel MSIX (unsigned) $dest\$file $hash"
} finally {
    $scratch=Get-Item -LiteralPath $stage
    if ($scratch.Parent.FullName.TrimEnd('\') -eq [IO.Path]::GetTempPath().TrimEnd('\') -and
        $scratch.Name -like 'WinDive-MSIX-*' -and !($scratch.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        [IO.Directory]::Delete($stage,$true)
    }
}
