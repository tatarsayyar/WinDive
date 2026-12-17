param([Parameter(Mandatory)][string]$DesktopExe)
$ErrorActionPreference = 'Stop'
$assembly = [Reflection.Assembly]::LoadFrom((Resolve-Path -LiteralPath $DesktopExe).Path)
$age = $assembly.GetType('Freefall', $true).GetMethod('RecentVision',[Reflection.BindingFlags]'NonPublic,Static')
function Test-VisionAge([string]$model, [datetime]$day, [bool]$manual, [bool]$expected) {
    if ($age.Invoke($null,@($model,$day,$manual)) -ne $expected) {
        throw "Unexpected age decision for $model on $day"
    }
}
$model = 'deepseek/deepseek-v4.1-flash-1214'
Test-VisionAge $model '2026-12-13' $false $false
Test-VisionAge $model '2026-12-14' $false $true
Test-VisionAge $model '2027-04-14' $false $true
Test-VisionAge $model '2027-04-15' $true $false
Test-VisionAge 'qwen/qwen3-vl-8b-instruct' '2026-12-17' $true $false
Test-VisionAge 'google/gemini-3.1-flash-lite' '2026-12-17' $false $false
Test-VisionAge 'custom-server-model' '2026-12-17' $false $false
Test-VisionAge 'custom-server-model' '2026-12-17' $true $true
Write-Output 'Screen model age checks passed'
