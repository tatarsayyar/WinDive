param([Parameter(Mandatory)][string]$Stage,[Parameter(Mandatory)][string]$Cache)
$ErrorActionPreference = 'Stop'
New-Item -ItemType Directory -Path $Cache -Force | Out-Null
$target = Join-Path $Stage 'speech'
New-Item -ItemType Directory -Path $target -Force | Out-Null
function Get-WinDiveResource([string]$file,[string]$url,[string]$hash) {
    $path = Join-Path $Cache $file
    if (!(Test-Path -LiteralPath $path)) {Invoke-WebRequest -Uri $url -OutFile $path -TimeoutSec 180}
    if ((Get-FileHash -LiteralPath $path).Hash -ne $hash) {throw "Unexpected hash of $file"}
    return $path
}
$wheel = Get-WinDiveResource 'vosk.zip' 'https://files.pythonhosted.org/packages/c0/4c/deb0861f7da9696f8a255f1731bb73e9412cca29c4b3888a3fcb2a930a59/vosk-0.3.45-py3-none-win_amd64.whl' '6994ddc68556c7e5730c3b6f6bad13320e3519b13ce3ed2aa25a86724e7c10ac'
$model = Get-WinDiveResource 'ru.zip' 'https://alphacephei.com/vosk/models/vosk-model-small-ru-0.22.zip' '961D5FF98A17F4AA6DE69864D0AA71FA5BAC682301D2B5D17A3F24C5C99A46D4'
$license = Get-WinDiveResource 'LICENSE.txt' 'https://www.apache.org/licenses/LICENSE-2.0.txt' 'CFC7749B96F63BD31C3C42B5C471BF756814053E847C10F3EB003417BC523D30'
Expand-Archive -LiteralPath $wheel -DestinationPath (Join-Path $Cache 'lib') -Force
Copy-Item -Path (Join-Path $Cache 'lib\vosk\*.dll') -Destination $target -Force
Expand-Archive -LiteralPath $model -DestinationPath $target -Force
Copy-Item -LiteralPath $license -Destination $target -Force
Set-Content -LiteralPath (Join-Path $target 'NOTICE.txt') -Encoding ASCII -Value @(
    'Vosk API 0.3.45 and vosk-model-small-ru-0.22 by Alpha Cephei, Apache License 2.0.'
    'https://github.com/alphacep/vosk-api','https://alphacephei.com/vosk/models'
    'Runtime libraries are redistributed unmodified from the Windows wheel.'
)
