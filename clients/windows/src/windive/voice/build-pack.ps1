# Build the optional speech archive from the verified WinDive 0.8.2 speech files.
param(
    [Parameter(Mandatory)][string]$Source,
    [Parameter(Mandatory)][string]$Output
)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression
$manifest = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'vosk.sha256')
$entries = [ordered]@{}
foreach($line in $manifest) {
    $sha, $name = $line -split '  ',2
    $path = Join-Path $Source $name
    if ((Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash -ne $sha) {throw "Invalid speech pack file $name"}
    $entries[$name] = $path
}
foreach($name in 'LICENSE.txt','NOTICE.txt','vosk-model-small-ru-0.22/README') {
    $entries[$name] = Join-Path $Source $name
}
$notices = [IO.File]::ReadAllText((Join-Path (Split-Path -Parent $Source) 'THIRD_PARTY_NOTICES.txt'))
$parts = $notices -split '(?m)^={72}\r?\n' | Where-Object {$_ -match '^MinGW/'}
if ($parts.Count -ne 3) {throw 'Check bundled MinGW notices'}
$stream = [IO.File]::Open($Output, 'CreateNew', 'Write')
try {
    $zip = [IO.Compression.ZipArchive]::new($stream, 'Create')
    try {
        foreach($name in @($entries.Keys) + 'MinGW-notices.txt') {
            $entry = $zip.CreateEntry("speech/$name",'Optimal')
            $entry.LastWriteTime = [DateTimeOffset]::new(2026,12,17,0,0,0,[TimeSpan]::Zero)
            $writer = $entry.Open()
            try {
                if ($name -eq 'MinGW-notices.txt') {
                    $bytes = [Text.Encoding]::UTF8.GetBytes(($parts -join ([char]10).ToString()))
                    $writer.Write($bytes,0,$bytes.Length)
                } else {
                    $inputStream = [IO.File]::OpenRead($entries[$name])
                    try { $inputStream.CopyTo($writer) } finally { $inputStream.Dispose() }
                }
            } finally { $writer.Dispose() }
        }
    } finally { $zip.Dispose() }
} finally { $stream.Dispose() }
(Get-FileHash -LiteralPath $Output -Algorithm SHA256).Hash
