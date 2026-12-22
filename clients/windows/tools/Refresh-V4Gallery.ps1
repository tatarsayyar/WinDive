# Offline native UI render. Run from any directory on Windows with Rust/MSVC installed.
# -OutputOnly leaves the Portable screenshots and their manifest untouched.
[CmdletBinding()]
param([switch]$OutputOnly)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path "$PSScriptRoot/../../..").Path
$ui = Join-Path $root 'clients/windows/src/windive'
$docs = Join-Path $root 'docs/screens'
$out = Join-Path $root 'clients/target/v4-final'
$names = foreach ($lang in 'en','ru') { foreach ($page in 'home','setup','settings') { "$lang-$page" } }
$frames = foreach ($page in 'home','pro') { foreach ($lang in 'ru','en') { foreach ($theme in 'dark','light') { "ui-$page-$lang-$theme" } } }
$extra = @('overlay-100','overlay-125','overlay-150','overlay-200','overlay-motion','ui-v4')
function Get-Stamp {
    $version = [regex]::Match([IO.File]::ReadAllText("$ui/main.rs"), 'const VERSION: &str = "([^"]+)";').Groups[1].Value
    if (!$version) { throw 'Missing WinDive version' }
    $paths = @('ui.rs','i18n.rs') + @(Get-ChildItem "$ui/ui/*.rs" -File | Sort-Object Name | ForEach-Object { "ui/$($_.Name)" })
    $source = ($paths | ForEach-Object { [IO.File]::ReadAllText("$ui/$_").Replace("`r`n", "`n") }) -join "`n"
    $sha = [Security.Cryptography.SHA256]::Create()
    try { $hash = [BitConverter]::ToString($sha.ComputeHash([Text.Encoding]::UTF8.GetBytes($source))).Replace('-', '') }
    finally { $sha.Dispose() }
    return "$version $hash"
}
function Get-InputStamp {
    $files = @(Get-ChildItem $ui -Recurse -File | Where-Object { $_.Extension -in '.rs','.html','.json','.ico','.svg','.rc','.manifest' }) +
        @(Get-Item "$root/clients/Cargo.toml", "$root/clients/Cargo.lock", "$root/clients/windows/Cargo.toml", "$root/clients/windows/build.rs")
    return (($files | Sort-Object FullName | ForEach-Object { "$($_.FullName) $((Get-FileHash -LiteralPath $_.FullName).Hash)" }) -join "`n")
}
$stamp = Get-Stamp
$inputs = Get-InputStamp
$scratch = Join-Path ([IO.Path]::GetTempPath()) ('windive-v4-gallery-' + [Guid]::NewGuid().ToString('N'))
[IO.Directory]::CreateDirectory($scratch) | Out-Null
$variables = @('LOCALAPPDATA','WINDIVE_GALLERY','WINDIVE_GALLERY_ANSWER','WINDIVE_UI_SHOWCASE','WINDIVE_UI_FRAMES','WINDIVE_SHOWCASE','WINDIVE_SHOWCASE_DPI_DIR','CARGO_NET_OFFLINE')
$previous = @{}
foreach ($name in $variables) { $previous[$name] = [Environment]::GetEnvironmentVariable($name, 'Process') }
try {
    $env:LOCALAPPDATA = Join-Path $scratch 'empty'
    $env:WINDIVE_GALLERY = $scratch
    $env:WINDIVE_GALLERY_ANSWER = $null
    $env:WINDIVE_UI_SHOWCASE = Join-Path $scratch 'ui-v4.png'
    $env:WINDIVE_UI_FRAMES = $scratch
    $env:WINDIVE_SHOWCASE = $null
    $env:WINDIVE_SHOWCASE_DPI_DIR = $null
    $env:CARGO_NET_OFFLINE = 'true'
    cargo test --locked --offline --manifest-path "$root/clients/Cargo.toml" -p windive --bin WinDive ui::gallery::release_gallery -- --exact --ignored --test-threads=1
    if ($LASTEXITCODE -ne 0) { throw 'Native UI render failed' }
    $env:WINDIVE_SHOWCASE = Join-Path $scratch 'overlay-motion.png'
    $env:WINDIVE_SHOWCASE_DPI_DIR = $scratch
    cargo test --locked --offline --manifest-path "$root/clients/Cargo.toml" -p windive --bin WinDive overlay::tests::showcase -- --exact --test-threads=1
    if ($LASTEXITCODE -ne 0) { throw 'Native overlay render failed' }
    if ((Get-Stamp) -cne $stamp -or (Get-InputStamp) -cne $inputs) { throw 'Build inputs changed during rendering; rerun after changes settle' }

    Add-Type -AssemblyName System.Drawing
    $format = [Drawing.Imaging.PixelFormat]::Format32bppRgb
    $frameHashes = @{}
    foreach ($name in @($names) + $frames) {
        $rawPath = Join-Path $scratch "$name.bgr"
        $raw = [IO.File]::ReadAllBytes($rawPath)
        if ($name -in $frames) {
            $width = 748; $height = 738
            $hash = (Get-FileHash -LiteralPath $rawPath).Hash
            if ($frameHashes.ContainsKey($hash)) { throw "Duplicate native frames: $name and $($frameHashes[$hash])" }
            $frameHashes[$hash] = $name
        } else { $width = 1196; $height = 1180 }
        if ($raw.Length -ne $width*$height*4) { throw "Unexpected client size in $name" }
        $bitmap = [Drawing.Bitmap]::new($width,$height,$format)
        try {
            $lock = $bitmap.LockBits([Drawing.Rectangle]::new(0,0,$width,$height),[Drawing.Imaging.ImageLockMode]::WriteOnly,$format)
            try { [Runtime.InteropServices.Marshal]::Copy($raw,0,$lock.Scan0,$raw.Length) }
            finally { $bitmap.UnlockBits($lock) }
            $bitmap.Save((Join-Path $scratch "$name.png"),[Drawing.Imaging.ImageFormat]::Png)
        } finally { $bitmap.Dispose() }
    }
    $pngHashes = @{}
    foreach ($name in $frames) {
        $hash = (Get-FileHash -LiteralPath (Join-Path $scratch "$name.png")).Hash
        if ($pngHashes.ContainsKey($hash)) { throw "Duplicate PNG frames: $name and $($pngHashes[$hash])" }
        $pngHashes[$hash] = $name
    }
    foreach ($name in @($names) + $frames + $extra) {
        $image = [Drawing.Image]::FromFile((Join-Path $scratch "$name.png"))
        try { if ($image.Width -le 0 -or $image.Height -le 0) { throw "Invalid PNG: $name" } }
        finally { $image.Dispose() }
    }
    [IO.Directory]::CreateDirectory($out) | Out-Null
    foreach ($name in @($names) + $frames + $extra) { Copy-Item -LiteralPath (Join-Path $scratch "$name.png") -Destination (Join-Path $out "$name.png") -Force }
    if (!$OutputOnly) {
        foreach ($name in $names) { Copy-Item -LiteralPath (Join-Path $scratch "$name.png") -Destination (Join-Path $docs "$name.png") -Force }
        $sums = foreach ($file in Get-ChildItem "$docs/*.png" -File | Sort-Object Name) { "$((Get-FileHash -LiteralPath $file.FullName).Hash)  $($file.Name)" }
        [IO.File]::WriteAllText((Join-Path $docs 'gallery.txt'), (@($stamp) + $sums -join "`n") + "`n", [Text.UTF8Encoding]::new($false))
    }
    if ((Get-Stamp) -cne $stamp -or (Get-InputStamp) -cne $inputs) { throw 'Build inputs changed during publication; rerun after changes settle' }
    Get-ChildItem -LiteralPath $out -Filter '*.png' -File | Sort-Object Name | Select-Object Name,Length
} finally {
    foreach ($name in $variables) { [Environment]::SetEnvironmentVariable($name, $previous[$name], 'Process') }
    # Only remove the explicitly expected files and empty directories, never an unknown profile tree.
    foreach ($name in @($names) + $frames) { foreach ($ext in 'bgr','png') { $file = Join-Path $scratch "$name.$ext"; if (Test-Path -LiteralPath $file -PathType Leaf) { Remove-Item -LiteralPath $file } } }
    foreach ($name in $extra) { $file = Join-Path $scratch "$name.png"; if (Test-Path -LiteralPath $file -PathType Leaf) { Remove-Item -LiteralPath $file } }
    $profile = Join-Path $scratch 'empty'
    $log = Join-Path $profile 'WinDive'
    foreach ($dir in @($profile,$log)) {
        if ((Test-Path -LiteralPath $dir) -and ((Get-Item -LiteralPath $dir -Force).Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw 'Unexpected link in temporary profile' }
    }
    foreach ($name in 'last-step.txt','last-error.txt') { $file = Join-Path $log $name; if (Test-Path -LiteralPath $file -PathType Leaf) { Remove-Item -LiteralPath $file } }
    foreach ($dir in @($log,$profile,$scratch)) { if (Test-Path -LiteralPath $dir) { [IO.Directory]::Delete($dir) } }
}
