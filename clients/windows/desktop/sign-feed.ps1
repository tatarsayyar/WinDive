param(
    [Parameter(Mandatory)][version]$Version,
    [string]$OutputDirectory = (Join-Path $PSScriptRoot '..\packaging\out')
)
$ErrorActionPreference='Stop'
if($Version.Build -lt 0 -or $Version.Revision -ge 0 -or $Version.Major -gt 255 -or
   $Version.Minor -gt 255 -or $Version.Build -gt 65535){ throw 'Expected a three-part MSI version' }
$folder=(Resolve-Path -LiteralPath $OutputDirectory).Path
$msi=Join-Path $folder "WinDive-$Version-x64.msi"
$package=Get-Item -LiteralPath $msi
if($package.Length -gt 200000000){ throw 'MSI exceeds the client download limit' }

# Sign the final MSI only after checking its embedded identity, not just its filename.
$guard=[IO.File]::OpenRead($msi)
try {
    $installer=New-Object -ComObject WindowsInstaller.Installer
    $db=$installer.OpenDatabase($msi,0)
    $view=$db.OpenView('SELECT * FROM `Property`')
    $view.Execute()
    $props=@{}
    while($row=$view.Fetch()){ $props[$row.StringData(1)]=$row.StringData(2) }
    $summary=$db.SummaryInformation(0)
    if($props.ProductName -cne 'WinDive' -or $props.ProductVersion -cne "$Version" -or
       $props.UpgradeCode -ne '{75BBDAC5-0A72-4EEA-9E43-C9E828C71010}' -or
       $summary.Property(7) -notlike 'x64;*'){ throw 'Wrong product, architecture or version' }
    $digest=(Get-FileHash -InputStream $guard -Algorithm SHA256).Hash
} finally {
    $guard.Dispose()
}
Add-Type -AssemblyName System.Security
$secret=Join-Path $env:LOCALAPPDATA 'Freefall\BuildSigning\private.dpapi'
$rsa=New-Object Security.Cryptography.RSACryptoServiceProvider
$rsa.PersistKeyInCsp=$false
$blob=$null
try {
    $blob=[Security.Cryptography.ProtectedData]::Unprotect([IO.File]::ReadAllBytes($secret),$null,[Security.Cryptography.DataProtectionScope]::CurrentUser)
    $rsa.ImportCspBlob($blob)
    if($rsa.KeySize -lt 2048 -or $rsa.ToXmlString($false) -cne [IO.File]::ReadAllText((Join-Path $PSScriptRoot 'updates.pub')).Trim()){throw 'Wrong signing key'}
    $product='WinDive-Windows-x64'
    $payload=[Text.Encoding]::ASCII.GetBytes("$product`n$Version`n$digest")
    $signature=[Convert]::ToBase64String($rsa.SignData($payload,'SHA256'))
    $doc=[ordered]@{product=$product;version="$Version";sha256=$digest;signature=$signature} | ConvertTo-Json
    [IO.File]::WriteAllText((Join-Path $folder 'WinDive-Windows.json'),$doc)
} finally {
    if($null -ne $blob){ [Array]::Clear($blob,0,$blob.Length) }
    $rsa.Dispose()
}
