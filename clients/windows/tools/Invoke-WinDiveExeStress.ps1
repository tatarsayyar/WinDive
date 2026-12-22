# Run from PowerShell with an explicit desktop-lab build under clients/target.
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string] $Exe
)
$ErrorActionPreference = 'Stop'
$target = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\target'))
$exePath = (Get-Item -LiteralPath $Exe).FullName
if (!$exePath.StartsWith($target + '\', [StringComparison]::OrdinalIgnoreCase) -or
    [IO.Path]::GetFileName($exePath) -ine 'WinDive.exe') {
    throw 'Use a build artifact named WinDive.exe under this checkout''s clients/target.'
}
# Reject reparse points along both paths before launching or creating scratch.
for ($p = $exePath; $p; $p = [IO.Path]::GetDirectoryName($p)) {
    if ((Get-Item -Force -LiteralPath $p).Attributes -band [IO.FileAttributes]::ReparsePoint) {
        throw 'Reparse points are not supported in the stress executable path.'
    }
}
$token = [Guid]::NewGuid().ToString('N')
$root = Join-Path $target "windive-exe-stress-$token"
New-Item -ItemType Directory -Path $root | Out-Null
try {
    [IO.File]::WriteAllText((Join-Path $root 'stress-token'), $token)
    $dirs = @{}
    foreach ($name in 'LocalAppData', 'AppData', 'UserProfile', 'ProgramData', 'Temp') {
        $dirs[$name] = (New-Item -ItemType Directory -Path (Join-Path $root $name)).FullName
    }
    $elapsed = [Diagnostics.Stopwatch]::StartNew()
    $pids = [Collections.Generic.HashSet[int]]::new()
    foreach ($round in 0..10) {
        $start = New-Object Diagnostics.ProcessStartInfo
        $start.FileName = $exePath
        $start.WorkingDirectory = $root
        $start.Arguments = "--exe-stress-child $token $round"
        $start.UseShellExecute = $false
        $start.RedirectStandardOutput = $true
        $start.RedirectStandardError = $true
        $start.StandardOutputEncoding = [Text.Encoding]::UTF8
        $start.StandardErrorEncoding = [Text.Encoding]::UTF8
        $start.EnvironmentVariables.Clear()
        foreach ($name in $dirs.Keys) { $start.EnvironmentVariables[$name] = $dirs[$name] }
        $start.EnvironmentVariables['SystemRoot'] = $env:SystemRoot
        $start.EnvironmentVariables['TMP'] = $dirs['Temp']
        $child = [Diagnostics.Process]::Start($start)
        try {
            $out = $child.StandardOutput.ReadToEndAsync()
            $err = $child.StandardError.ReadToEndAsync()
            $exited = $child.WaitForExit(60000)
            if (!$exited) { $child.Kill(); $child.WaitForExit() }
            $lines = @(($out.GetAwaiter().GetResult() -split '\r?\n') | Where-Object { $_.Length })
            $lines | Write-Output
            $stderr = $err.GetAwaiter().GetResult().Trim()
            if (!$exited) { throw "Round $round timed out. No-modal check failed to complete. $stderr" }
            if ($child.ExitCode -ne 0 -or $stderr) { throw "Round $round exited $($child.ExitCode): $stderr" }
            $metrics = $lines | ForEach-Object { ConvertFrom-Json -InputObject $_ }
            $record = @($metrics | Where-Object { $_.PSObject.Properties['round'] })
            if ($record.Count -ne 1 -or $record[0].round -ne $round -or $record[0].pid -ne $child.Id -or
                $record[0].dialog_events -ne 0 -or $record[0].unexpected_window -ne $false -or
                $record[0].private_station -ne $true -or !$pids.Add($child.Id)) {
                throw "Round $round did not return a valid process/modal record. Use a desktop-lab build."
            }
            if ($round -eq 1) {
                $redraw = @($metrics | Where-Object { $_.PSObject.Properties['redraw_requests'] })
                if ($redraw.Count -ne 1 -or $redraw[0].redraw_requests -ne 300 -or $redraw[0].verified_uploads -ne 300 -or
                    $redraw[0].redraw_path -ne 'private_layered_fixture') {
                    throw 'No qualifying redraw measurement.'
                }
            }
        } finally {
            if (!$child.HasExited) { $child.Kill(); $child.WaitForExit() }
            $child.Dispose()
        }
    }
    Write-Output "PASS (private station): 11 launches / 10 restarts, seed + persisted reads + reset + cold reset read; 300 fixture uploads verified; $($elapsed.ElapsedMilliseconds) ms"
} finally {
    Remove-Item -LiteralPath $root -Recurse -Force
}
