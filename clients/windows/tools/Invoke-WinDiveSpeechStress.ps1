# Use the WinDive unit-test executable reported by:
# cargo test --offline --locked --manifest-path clients/Cargo.toml -p windive --bin WinDive --no-run
# Pass the two existing local model directories explicitly. No installer is run.
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string] $TestExe,
    [Parameter(Mandatory = $true)][string] $AsrPack,
    [Parameter(Mandatory = $true)][string] $EdgePack,
    [ValidateRange(1, 3600)][int] $TimeoutSeconds = 900
)

$ErrorActionPreference = 'Stop'
$test = 'voice::speech_phase_b::offline_corpus'
$target = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\target'))
$unsafeAttrs = [IO.FileAttributes]::ReparsePoint -bor [IO.FileAttributes]::Offline

function Get-LocalItem([string] $Path) {
    $full = [IO.Path]::GetFullPath($ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Path))
    if ($full -notmatch '^[A-Za-z]:\\[^:]*$' -or
        [IO.DriveInfo]::new($full.Substring(0, 3)).DriveType -ne [IO.DriveType]::Fixed) {
        throw 'Use ordinary paths on a fixed local drive.'
    }
    $components = [Collections.Generic.Stack[string]]::new()
    for ($p = $full; $p; $p = [IO.Path]::GetDirectoryName($p)) { $components.Push($p) }
    foreach ($p in $components) {
        $item = Get-Item -LiteralPath $p -Force
        if ($item.Attributes -band $unsafeAttrs) { throw "Not a plain local file or directory: $p" }
    }
    return $item
}

function Copy-ReadOnlyPack([IO.DirectoryInfo] $Source, [string] $Destination) {
    [void] [IO.Directory]::CreateDirectory($Destination)
    foreach ($item in $Source.EnumerateFileSystemInfos()) {
        if ($item.Attributes -band $unsafeAttrs) { throw "Not a plain local pack member: $($item.FullName)" }
        $dest = Join-Path $Destination $item.Name
        if ($item -is [IO.DirectoryInfo]) {
            Copy-ReadOnlyPack $item $dest
        } else {
            # Copy bytes, not ACLs, streams, attributes, or links to installed files.
            $inputFile = [IO.File]::OpenRead($item.FullName)
            try {
                $outputFile = [IO.File]::Open($dest, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write)
                try { $inputFile.CopyTo($outputFile) } finally { $outputFile.Dispose() }
            } finally { $inputFile.Dispose() }
            [IO.File]::SetAttributes($dest, [IO.FileAttributes]::ReadOnly)
        }
    }
}

$exe = Get-LocalItem $TestExe
$asr = Get-LocalItem $AsrPack
$edge = Get-LocalItem $EdgePack
if ($exe -isnot [IO.FileInfo] -or $exe.Name -notmatch '^WinDive-[a-f0-9]+\.exe$' -or
    !$exe.FullName.StartsWith($target + '\', [StringComparison]::OrdinalIgnoreCase)) {
    throw 'Use the trusted WinDive unit-test executable built under clients/target, not WinDive.exe.'
}
if ($asr -isnot [IO.DirectoryInfo] -or $asr.Name -notmatch '^gigaam-v4(-r[0-9]+-[0-9]+)?$' -or
    $edge -isnot [IO.DirectoryInfo] -or $edge.Name -ine 'gigaedge-tts') {
    throw 'Pass a GigaAM v4 ASR pack and the gigaedge-tts pack as separate directories.'
}
foreach ($p in (Join-Path $asr.FullName 'manifest.json'),
              (Join-Path $asr.FullName 'dictation'),
              (Join-Path $edge.FullName 'model'),
              (Join-Path $edge.FullName 'eou\model\eou.onnx')) {
    $null = Get-LocalItem $p
}

$scratch = (New-Item -ItemType Directory -Path (Join-Path $target "phase-b-$([Guid]::NewGuid().ToString('N'))")).FullName
try {
    $dirs = @{}
    foreach ($name in 'LOCALAPPDATA', 'APPDATA', 'USERPROFILE', 'PROGRAMDATA', 'TEMP') {
        $dirs[$name] = [IO.Directory]::CreateDirectory((Join-Path $scratch $name)).FullName
    }
    $models = Join-Path $dirs['LOCALAPPDATA'] 'WinDive\Models'
    $stagedAsr = Join-Path $models $asr.Name
    Copy-ReadOnlyPack $asr $stagedAsr
    Copy-ReadOnlyPack $edge (Join-Path $models 'gigaedge-tts')

    $start = New-Object Diagnostics.ProcessStartInfo
    $start.FileName = $exe.FullName
    $start.Arguments = "$test --exact --nocapture --test-threads=1"
    $start.WorkingDirectory = $scratch
    $start.UseShellExecute = $false
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    $start.StandardOutputEncoding = [Text.Encoding]::UTF8
    $start.StandardErrorEncoding = [Text.Encoding]::UTF8
    # No inherited service credentials, profile selection, or network settings.
    $start.EnvironmentVariables.Clear()
    foreach ($name in $dirs.Keys) { $start.EnvironmentVariables[$name] = $dirs[$name] }
    $start.EnvironmentVariables['SystemRoot'] = $env:SystemRoot
    $start.EnvironmentVariables['TMP'] = $dirs['TEMP']
    $start.EnvironmentVariables['HOME'] = $dirs['USERPROFILE']
    $start.EnvironmentVariables['WINDIVE_PHASE_B_PACK'] = $stagedAsr

    $child = [Diagnostics.Process]::Start($start)
    try {
        $stdout = $child.StandardOutput.ReadToEndAsync()
        $stderr = $child.StandardError.ReadToEndAsync()
        $exited = $child.WaitForExit($TimeoutSeconds * 1000)
        if (!$exited) { $child.Kill(); $child.WaitForExit() }
        $output = $stdout.GetAwaiter().GetResult()
        Write-Output $output.TrimEnd()
        $errors = $stderr.GetAwaiter().GetResult().TrimEnd()
        if ($errors) { [Console]::Error.WriteLine($errors) }
        if (!$exited) { throw 'Phase B timed out.' }
        if ($child.ExitCode -ne 0) { throw "Phase B failed (exit $($child.ExitCode))." }
        if ($output -cnotmatch '(?m)^phase_b_completed\r?$') {
            throw 'Phase B did not complete a real-model run (test missing or opt-in skipped).'
        }
    } finally {
        if (!$child.HasExited) { $child.Kill(); $child.WaitForExit() }
        $child.Dispose()
    }
} finally {
    # Only remove this invocation's private copies, never either source pack.
    Remove-Item -LiteralPath $scratch -Recurse -Force
}
