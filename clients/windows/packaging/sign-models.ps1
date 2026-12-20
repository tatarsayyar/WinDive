param([string]$Folder,[switch]$Routes)
$kind=if($Routes){"settings"}else{"giga"}
$name=if($Routes){"models-routes"}else{"models"}
$domain=if($Routes){"WinDive-Routes-v1"}else{"WinDive-Models-v1"}
if(!$Folder){$Folder="$PSScriptRoot\..\src\windive\$kind"}
$ErrorActionPreference='Stop'
$manifest="$PSScriptRoot\..\..\Cargo.toml"
cargo build --locked --manifest-path $manifest -p freefall-windows --example sign_models
if($LASTEXITCODE){throw 'Could not build offline signer'}
$target=(cargo metadata --locked --manifest-path $manifest --format-version 1 --no-deps|ConvertFrom-Json).target_directory
$payload=(Resolve-Path "$Folder\$name.payload.json").Path
$private=Join-Path $env:LOCALAPPDATA 'Freefall\BuildSigning'
Add-Type -AssemblyName System.Security
$rsa=New-Object Security.Cryptography.RSACryptoServiceProvider
$rsa.PersistKeyInCsp=$false
$scope=[Security.Cryptography.DataProtectionScope]::CurrentUser
try {
    $plain=[Security.Cryptography.ProtectedData]::Unprotect([IO.File]::ReadAllBytes("$private\private.dpapi"),$null,$scope)
    $rsa.ImportCspBlob($plain)
    $public=(Resolve-Path "$PSScriptRoot\..\desktop\updates.pub").Path
    if($rsa.ToXmlString($false) -cne [IO.File]::ReadAllText($public).Trim()){throw 'Wrong signing key'}
    $keyfile="$private\models-ed25519.dpapi"
    if(!(Test-Path -LiteralPath $keyfile)){
        $seed=New-Object byte[] 32
        [Security.Cryptography.RandomNumberGenerator]::Create().GetBytes($seed)
        $file=[IO.File]::Open($keyfile,'CreateNew','Write','None')
        try{$enc=[Security.Cryptography.ProtectedData]::Protect($seed,$null,$scope);$file.Write($enc,0,$enc.Length)}finally{$file.Dispose()}
    }else{$seed=[Security.Cryptography.ProtectedData]::Unprotect([IO.File]::ReadAllBytes($keyfile),$null,$scope)}
    $psi=[Diagnostics.ProcessStartInfo]::new("$target\debug\examples\sign_models.exe",('"'+$payload+'"'))
    $psi.UseShellExecute=$false
    $psi.CreateNoWindow=$true
    $psi.RedirectStandardInput=$true
    $psi.RedirectStandardOutput=$true
    $proc=[Diagnostics.Process]::Start($psi)
    $proc.StandardInput.BaseStream.Write($seed,0,32)
    $proc.StandardInput.Close()
    $pub=$proc.StandardOutput.ReadLine()
    $sig=$proc.StandardOutput.ReadLine()
    $proc.WaitForExit()
    if($proc.ExitCode){throw 'Signing failed'}
    $body=[Convert]::ToBase64String([IO.File]::ReadAllBytes($payload))
    $msg=[Text.Encoding]::ASCII.GetBytes("$domain~$pub~$body")
    $proof=[Convert]::ToBase64String($rsa.SignData($msg,'SHA256'))
    $envelope=[ordered]@{payload=$body;ed25519=$sig;signer=$pub;authorization=$proof}
    [IO.File]::WriteAllText("$Folder\$name.json",($envelope|ConvertTo-Json -Compress),[Text.UTF8Encoding]::new($false))
}finally{
    if($null -ne $plain){[Array]::Clear($plain,0,$plain.Length)}
    if($null -ne $seed){[Array]::Clear($seed,0,$seed.Length)}
    $rsa.Dispose()
}