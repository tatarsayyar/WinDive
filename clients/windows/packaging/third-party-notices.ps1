param(
    [Parameter(Mandatory)][string] $Stage,
    [string] $HostPython = "python",
    [string] $OutputDirectory = $Stage,
    [string] $RuntimeLicenses
)
$ErrorActionPreference = 'Stop'
$options = @('--stage', $Stage, '--output', $OutputDirectory)
if ($RuntimeLicenses) { $options += @('--runtime-licenses', $RuntimeLicenses) }
& $HostPython -I -B (Join-Path $PSScriptRoot 'third_party_notices.py') @options
if ($LASTEXITCODE -ne 0) { throw "Windows third-party notice generation failed" }
