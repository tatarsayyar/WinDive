param(
    [Parameter(Mandatory)][version]$Version,
    [string]$OutputDirectory = (Join-Path $PSScriptRoot '..\packaging\out')
)
$ErrorActionPreference='Stop'
$folder=(Resolve-Path -LiteralPath $OutputDirectory).Path
$work=New-Item -ItemType Directory -Path (Join-Path ([IO.Path]::GetTempPath()) ([Guid]::NewGuid().ToString('N')))
$source=Join-Path $work.FullName 'Check.cs'
$exe=Join-Path $work.FullName 'Check.exe'
$pub=Join-Path $PSScriptRoot 'updates.pub'
try {
    [IO.File]::WriteAllText($source,@'
class Check {
    static int Main(string[] args){
        try { Updates.ValidateRelease(args[0], System.Version.Parse(args[1]));return 0; }
        catch(System.Exception){return 1;}
    }
}
'@)
    & "$env:WINDIR\Microsoft.NET\Framework64\v4.0.30319\csc.exe" /nologo /codepage:65001 /r:System.Web.Extensions.dll "/resource:$pub,updates.pub" "/out:$exe" $source (Join-Path $PSScriptRoot 'Updates.cs')
    if($LASTEXITCODE -ne 0){ throw 'Cannot compile the Windows update verifier' }
    & $exe $folder "$Version"
    if($LASTEXITCODE -ne 0){ throw 'Invalid WinDive manifest, signature, version or MSI' }
    Write-Output "WinDive $Version signature and SHA-256 verified"
} finally {
    foreach($file in $source,$exe){ if(Test-Path -LiteralPath $file){ Remove-Item -LiteralPath $file } }
    [IO.Directory]::Delete($work.FullName)
}
