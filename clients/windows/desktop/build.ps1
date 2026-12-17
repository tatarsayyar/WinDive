param([Parameter(Mandatory)][string]$Stage,[Parameter(Mandatory)][version]$Version,[string]$Revision="")
$ErrorActionPreference='Stop'
$src = $PSScriptRoot
$buildId = if ($Revision) { $Revision } else { git -C $src rev-parse HEAD }
if ($buildId -notmatch '^[0-9a-f]{40}$') {throw 'Expected a Git revision'}
$versionFile = Join-Path (Split-Path -Parent $Stage) 'Version.cs'
[IO.File]::WriteAllText($versionFile,("[assembly:System.Reflection.AssemblyVersion("""+$Version.ToString(3)+".0"")] static class Build {internal const string Source="""+$buildId+""";}"))
$exe=Join-Path $Stage 'FreefallOpenAI.exe'
$pub=Join-Path $src 'updates.pub'
$wpf="$env:WINDIR\Microsoft.NET\Framework64\v4.0.30319\WPF"
$xaml=Join-Path $src 'Main.xaml'
$ico=Join-Path $src 'windive.ico'
$feedArgs=@()
if ($env:WINDIVE_RELEASE_REPOSITORY) {
    $repo=$env:WINDIVE_RELEASE_REPOSITORY
    if ($repo -cnotmatch '^[A-Za-z0-9][A-Za-z0-9-]{0,38}/[A-Za-z0-9][A-Za-z0-9_.-]{0,99}$') { throw 'Expected OWNER/REPOSITORY' }
    $repoPath=Join-Path (Split-Path -Parent $Stage) 'windive.repo'
    [IO.File]::WriteAllText($repoPath,$repo)
    $feedArgs=@("/resource:$repoPath,windive.repo")
}
& "$env:WINDIR\Microsoft.NET\Framework64\v4.0.30319\csc.exe" @feedArgs /nologo /codepage:65001 /target:winexe /platform:x64 /optimize+ "/win32icon:$ico" /r:System.Web.Extensions.dll /r:System.Security.dll /r:Microsoft.CSharp.dll /r:System.Xaml.dll /r:System.Windows.Forms.dll /r:System.Drawing.dll "/r:$wpf\PresentationCore.dll" "/r:$wpf\PresentationFramework.dll" "/r:$wpf\WindowsBase.dll" "/r:$wpf\System.Speech.dll" "/resource:$xaml,Main.xaml" "/resource:$pub,updates.pub" "/resource:$ico,windive.ico" "/out:$exe" $versionFile (Join-Path $src Freefall.cs) (Join-Path $src Connections.cs) (Join-Path $src Updates.cs) (Join-Path $src OfficeTransfer.cs) (Join-Path $src WindowsApps.cs) (Join-Path $src TypeHandoff.cs)
if ($LASTEXITCODE -ne 0) {throw 'Desktop build failed'}
Copy-Item -LiteralPath (Join-Path $src 'session.py') -Destination $Stage -Force
