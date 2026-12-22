# Run from PowerShell 7 with the Windows SDK and Rust MSVC toolchain.
[CmdletBinding()]
param([switch]$Check, [switch]$Store)
if ($Check -and $Store) {throw 'Use -Check for the portable gallery or -Store for the listing.'}
$ErrorActionPreference='Stop'
$root=(Resolve-Path -LiteralPath "$PSScriptRoot/../../..").Path
$dest=Join-Path $root 'docs/screens'
$ui=Join-Path $root 'clients/windows/src/windive'
$version=[regex]::Match([IO.File]::ReadAllText("$ui/main.rs"),'const VERSION: &str = "([^"]+)";').Groups[1].Value
if (!$version) { throw 'Missing WinDive version' }
$features=@()
if ($Store) {
    $dest=Join-Path $PSScriptRoot "out/Store-$version/Listing"
    $features=@('--features','microsoft-store')
}
$paths=@('ui.rs','i18n.rs')+@(Get-ChildItem "$ui/ui/*.rs" -File | Sort-Object Name | ForEach-Object { "ui/$($_.Name)" })
$source=($paths | ForEach-Object { [IO.File]::ReadAllText("$ui/$_").Replace("`r`n","`n") }) -join "`n"
# Keep the read-only -Check path available in Windows PowerShell as well.
$sha = [Security.Cryptography.SHA256]::Create()
try { $stamp = $version + ' ' + [BitConverter]::ToString($sha.ComputeHash([Text.Encoding]::UTF8.GetBytes($source))).Replace('-', '') }
finally { $sha.Dispose() }
$manifest=Join-Path $dest 'gallery.txt'
if ($Check) {
    if (!(Test-Path -LiteralPath $manifest) -or (Get-Content -LiteralPath $manifest -First 1) -cne $stamp) {
        throw 'The published screens do not match this UI. Run clients/windows/packaging/gallery.ps1 and review both languages.'
    }
    $entries=Get-Content -LiteralPath $manifest | Select-Object -Skip 1
    foreach($lang in 'en','ru') {
        foreach($screen in 'home','setup','settings') {
            $name="$lang-$screen.png"
            if ($entries -cnotcontains "$((Get-FileHash -LiteralPath "$dest/$name").Hash)  $name") { throw "Wrong screenshot $name" }
        }
    }
    Write-Host "Verified all six screenshots for $version"
    return
}
$oldLocal=$env:LOCALAPPDATA
$oldGallery=$env:WINDIVE_GALLERY
$scratch=[IO.Directory]::CreateTempSubdirectory('windive-gallery-').FullName
try {
    $env:LOCALAPPDATA=Join-Path $scratch 'empty'
    $env:WINDIVE_GALLERY=$scratch
    cargo test --locked --manifest-path "$root/clients/Cargo.toml" -p windive --bin WinDive @features ui::gallery::release_gallery -- --exact --ignored
    if ($LASTEXITCODE) { throw 'Native UI render failed' }
    [IO.Directory]::CreateDirectory($dest) | Out-Null
    Add-Type -AssemblyName System.Drawing
    $format=[Drawing.Imaging.PixelFormat]::Format32bppRgb
    foreach ($locale in 'en','ru') {
        foreach ($page in 'home','setup','settings') {
            $name="$locale-$page"
            $raw=[IO.File]::ReadAllBytes((Join-Path $scratch "$name.bgr"))
            if ($raw.Length -ne 1196*1180*4) { throw "Unexpected client size in $name" }
            $bitmap=[Drawing.Bitmap]::new(1196,1180,$format)
            try {
                $lock=$bitmap.LockBits([Drawing.Rectangle]::new(0,0,1196,1180),[Drawing.Imaging.ImageLockMode]::WriteOnly,$format)
                try { [Runtime.InteropServices.Marshal]::Copy($raw,0,$lock.Scan0,$raw.Length) }
                finally { $bitmap.UnlockBits($lock) }
                $png=Join-Path $dest "$name.png"
                if ($Store) {
                    # Center the original native render without stretching it or including any desktop pixels.
                    $screen=[Drawing.Bitmap]::new(1800,1260,$format)
                    $graphics=[Drawing.Graphics]::FromImage($screen)
                    try {
                        $graphics.Clear([Drawing.Color]::FromArgb(232,235,240))
                        $graphics.DrawImageUnscaled($bitmap,302,40)
                        $screen.Save($png,[Drawing.Imaging.ImageFormat]::Png)
                    } finally { $graphics.Dispose();$screen.Dispose() }
                } else { $bitmap.Save($png,[Drawing.Imaging.ImageFormat]::Png) }
            } finally { $bitmap.Dispose() }
        }
    }
    if ($Store) { Write-Host "Store listing screenshots in $dest"; return }
    $sums=foreach ($file in Get-ChildItem -Path "$dest/*.png" -File | Sort-Object Name) {
        "$((Get-FileHash -LiteralPath $file.FullName).Hash)  $($file.Name)"
    }
    [IO.File]::WriteAllText($manifest,(@($stamp)+$sums -join "`n")+"`n")
} finally {
    $env:LOCALAPPDATA=$oldLocal
    $env:WINDIVE_GALLERY=$oldGallery
    foreach ($lang in 'en','ru') {
        foreach ($screen in 'home','setup','settings') {
            $rawFile=Join-Path $scratch "$lang-$screen.bgr"
            if (Test-Path -LiteralPath $rawFile) { Remove-Item -LiteralPath $rawFile }
        }
    }
    # The status bar can write diagnostics in the gallery's temporary profile.
    $profileRoot=Join-Path $scratch 'empty'
    $logDir=Join-Path $profileRoot 'WinDive'
    foreach ($directory in @($profileRoot,$logDir)) {
        if ((Test-Path -LiteralPath $directory) -and
            ((Get-Item -LiteralPath $directory -Force).Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            throw 'Unexpected link in gallery output'
        }
    }
    foreach ($entry in 'last-step.txt','last-error.txt') {
        $file=Join-Path $logDir $entry
        if (Test-Path -LiteralPath $file -PathType Leaf) { Remove-Item -LiteralPath $file }
    }
    foreach ($directory in @($logDir,$profileRoot,$scratch)) {
        if (Test-Path -LiteralPath $directory) { [IO.Directory]::Delete($directory) }
    }
}
