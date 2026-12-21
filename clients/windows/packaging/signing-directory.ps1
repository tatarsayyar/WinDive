# Offline signing host only. The shipped application never needs this directory.
# Prefer WinDive for new signing setups. Do not move or copy an existing identity.
param([string]$LocalRoot = $env:LOCALAPPDATA)
$primary = Join-Path $LocalRoot 'WinDive\BuildSigning'
if (!(Test-Path -LiteralPath $primary)) {
    $legacy = Join-Path $LocalRoot 'Freefall\BuildSigning'
    if (Test-Path -LiteralPath $legacy -PathType Container) { return $legacy }
}
return $primary
