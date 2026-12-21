param([Parameter(Mandatory)][string]$OutputDirectory)
$ErrorActionPreference='Stop'
$dir=(Resolve-Path -LiteralPath $OutputDirectory).Path
$exe=Join-Path $dir 'WinDive.exe'
$version=(Get-Item -LiteralPath $exe).VersionInfo.ProductVersion
if($version -cnotmatch '^\d+\.\d+\.\d+(-rc\d+)?$'){throw 'Invalid product version'}
$product='WinDive-Rust-Windows-x64'
$feed=Join-Path $dir 'WinDive-Rust.json'
$hash=(Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash
$secret=Join-Path (& "$PSScriptRoot/signing-directory.ps1") 'private.dpapi'
Add-Type -AssemblyName System.Security
$rsa=New-Object Security.Cryptography.RSACryptoServiceProvider
$rsa.PersistKeyInCsp=$false
$plain=$null
try {
    $plain=[Security.Cryptography.ProtectedData]::Unprotect([IO.File]::ReadAllBytes($secret),$null,[Security.Cryptography.DataProtectionScope]::CurrentUser)
    $rsa.ImportCspBlob($plain)
    $public=(Resolve-Path -LiteralPath "$PSScriptRoot\..\desktop\updates.pub").Path
    if($rsa.KeySize -lt 2048 -or $rsa.ToXmlString($false) -cne [IO.File]::ReadAllText($public).Trim()){throw 'Wrong signing key'}
    $toSign=[Text.Encoding]::ASCII.GetBytes("$product`n$version`n$hash")
    $sig=[Convert]::ToBase64String($rsa.SignData($toSign,'SHA256'))
    [IO.File]::WriteAllText($feed,([ordered]@{product=$product;version=$version;sha256=$hash;signature=$sig}|ConvertTo-Json))
}finally{
    if($null -ne $plain){[Array]::Clear($plain,0,$plain.Length)}
    $rsa.Dispose()
}
$run=Start-Process -FilePath $exe -ArgumentList "--verify-update `"$feed`" `"$exe`"" -WindowStyle Hidden -Wait -PassThru
if ($run.ExitCode){throw 'The Rust binary rejected the signature'}
