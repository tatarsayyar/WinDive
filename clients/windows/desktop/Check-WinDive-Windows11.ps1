#requires -Version 5.1
# Run in a normal 64-bit PowerShell session. No downloads or report files.
[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$expected = '0.8.2'

function Test-WinDiveCommand {
    param([string] $File, [string] $Arguments, [string] $Marker)

    if (-not (Test-Path -LiteralPath $File -PathType Leaf)) { return 'нет файла' }
    $process = New-Object System.Diagnostics.Process
    try {
        $start = $process.StartInfo
        $start.FileName = $File
        $start.WorkingDirectory = [System.IO.Path]::GetDirectoryName($File)
        $start.Arguments = $Arguments
        $start.UseShellExecute = $false
        $start.CreateNoWindow = $true
        $start.RedirectStandardOutput = $true
        $start.RedirectStandardError = $true
        $start.RedirectStandardInput = $true
        if (-not $process.Start()) { return 'не запущено' }
        $process.StandardInput.Close()
        # Drain both streams. Keep paths, exceptions and provider settings out of the report.
        $stdout = $process.StandardOutput.ReadToEndAsync()
        $stderr = $process.StandardError.ReadToEndAsync()
        if (-not $process.WaitForExit(90000)) {
            $process.Kill()
            return 'нет ответа за 90 с'
        }
        $output = $stdout.GetAwaiter().GetResult()
        $errors = $stderr.GetAwaiter().GetResult()
        if ($process.ExitCode -eq 0 -and $output -match $Marker) { return 'ОК' }
        # This Windows client reports its usage on stderr and returns 2 for --help.
        if ($Arguments -eq '--help' -and $process.ExitCode -eq 2 -and $errors -match '^usage: --fake ') {
            return 'ОК'
        }
        if ($errors -match 'No module named .?freefall\.live\.(native_audio|gigaam)') {
            return 'модуль отсутствует'
        }
        if ($process.ExitCode -eq 2 -and ($output + $errors).Contains('GigaAM not installed')) {
            return 'нужен пакет модели'
        }
        return 'проверка не пройдена'
    } catch {
        return 'ошибка запуска'
    } finally {
        $process.Dispose()
    }
}

Write-Output "WinDive $expected | Локальная диагностика Windows 11 x64"
if (-not [Environment]::Is64BitProcess -or $env:OS -ne 'Windows_NT') {
    Write-Output 'Нужен 64-разрядный PowerShell для Windows.'
    exit 1
}

$windows11 = $false
try {
    $os = Get-ItemProperty -LiteralPath 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion'
    $type = (Get-ItemProperty -LiteralPath 'HKLM:\SYSTEM\CurrentControlSet\Control\ProductOptions').ProductType
    $build = [int]$os.CurrentBuildNumber
    # Windows Server 2025 and Windows 11 24H2 both use build 26100.
    $windows11 = $type -eq 'WinNT' -and $os.CurrentMajorVersionNumber -eq 10 -and $build -ge 22000
    $name = if ($windows11) { 'Windows 11' }
            elseif ($type -in 'ServerNT', 'LanmanNT') { 'Windows Server' }
            elseif ($type -eq 'WinNT' -and $build -ge 10240) { 'Windows 10' }
            else { 'Windows' }
    $arch = [Environment]::GetEnvironmentVariable('PROCESSOR_ARCHITECTURE', 'Machine')
    if ($arch -notin 'AMD64', 'ARM64', 'x86') { $arch = 'неизвестная архитектура' }
    Write-Output "ОС | $name $arch, сборка $build.$([int]$os.UBR)"
    $windows11 = $windows11 -and $arch -eq 'AMD64'
} catch {
    $windows11 = $false
    Write-Output 'ОС | Не удалось определить версию.'
}

$root = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'WinDive'
$desktop = Join-Path $root 'FreefallOpenAI.exe'
$python = Join-Path $root 'brain\python\python.exe'
$client = Join-Path $root 'bin\freefall-windows.exe'
$version = 'не найдена'
try {
    $version = [Reflection.AssemblyName]::GetAssemblyName($desktop).Version.ToString(3)
} catch {}
Write-Output "Установленная версия WinDive | $version"

$shortcut = $false
try {
    $link = Join-Path ([Environment]::GetFolderPath('CommonPrograms')) 'WinDive.lnk'
    if ((Test-Path -LiteralPath $link -PathType Leaf) -and (Test-Path -LiteralPath $desktop -PathType Leaf)) {
        $shortcut = (New-Object -ComObject WScript.Shell).CreateShortcut($link).TargetPath -eq $desktop
    }
} catch {}
if ($shortcut) { Write-Output 'Ярлык в меню «Пуск» | ОК' }
else { Write-Output 'Ярлык в меню «Пуск» | Не найден или неверная цель' }

$cli = Test-WinDiveCommand $client '--help' 'usage'
$brain = Test-WinDiveCommand $python '-I -B -m freefall.cli --help' 'usage'
$probe = '-I -B -c "from freefall.live.native_audio import available,rms_absolute; print(available() and rms_absolute(bytes([0,128])*480)==32768)"'
$rust = Test-WinDiveCommand $python $probe '(?m)^True\s*$'
$vosk = Test-WinDiveCommand $python '-I -B -c "from freefall.live.windows_keys import preload_model; print(preload_model())"' '(?m)^True\s*$'
Write-Output "Встроенная речь Vosk | $vosk"
$giga = Test-WinDiveCommand $python '-I -B -m freefall.live.gigaam check' 'GigaAM v4 .*ready'
Write-Output "Клиент Windows | $cli"
Write-Output "Движок WinDive | $brain"
Write-Output "Rust, обработка тестового сигнала | $rust"
Write-Output "GigaAM v4 (по выбору), распознавание тишины | $giga"

$passed = $windows11 -and $version -eq $expected -and $shortcut -and
          $cli -eq 'ОК' -and $brain -eq 'ОК' -and $rust -eq 'ОК' -and $vosk -eq 'ОК'
if ($passed) { Write-Output 'Локальные проверки на Windows 11 x64 пройдены.' }
else { Write-Output "Полная проверка WinDive $expected на Windows 11 x64 не подтверждена." }
Write-Output ''
Write-Output 'Проверьте вручную на пустых тестовых окнах'
Write-Output '1. Запустите WinDive из меню «Пуск». Выберите Vosk или GigaAM и нужный микрофон.'
Write-Output '2. Закройте приватные окна. Включите Live, произнесите команду в Блокноте и проверьте результат.'
Write-Output '3. Проверьте переход в Калькулятор и обратно, паузу при диктовке Type и возврат микрофона.'
Write-Output '4. Остановите Live. Перезапустите программу и проверьте сохранение настроек.'
Write-Output 'Скрипт не проверял живой голос, доступность облачных моделей или задержку команд.'
if (-not $passed) { exit 1 }
