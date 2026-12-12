param(
    [ValidateSet('Recommended', 'Performance', 'Experiment', 'Diagnostic', 'Safe', 'Sequential', 'Round45', 'Round52')][string]$Profile = 'Recommended',
    [string]$ConfigPath,
    [string]$DataPath = (Join-Path $PSScriptRoot 'data'),
    [string]$BinaryPath,
    [string]$LogPath,
    [ValidateRange(1, 255)][int]$Tickrate,
    [ValidateRange(1, 65535)][int]$Port,
    [string]$AppDataPath,
    [switch]$Offline,
    [string]$TelemetryAddress = '127.0.0.1:9700',
    [switch]$Diagnostic,
    [string]$ProfilePath = 'D:\SLRusted-night\18-round45-final-target\real-runtime-profiles'
)

$ErrorActionPreference = 'Stop'
$round45Release = 'D:\SLRusted-night\18-round45-final-target\release'
$round52Release = Join-Path $PSScriptRoot 'target\round52\release'
$round53Release = Join-Path $PSScriptRoot 'target\round53\release'
$collect = $Diagnostic -or $Profile -eq 'Diagnostic'
if (-not $ConfigPath) {
    $preset = switch ($Profile) {
        'Performance' { 'performance' }
        { $_ -in 'Experiment', 'Diagnostic' } { 'experiment' }
        default { 'recommended' }
    }
    $ConfigPath = Join-Path $PSScriptRoot "configs\round45-$preset.toml"
    if (-not $PSBoundParameters.ContainsKey('Tickrate')) {
        $Tickrate = if ($Profile -in 'Safe', 'Sequential') { 60 } else { 120 }
    }
}
if (-not $BinaryPath) {
    if ($Profile -eq 'Round45') {
        $BinaryPath = Join-Path $round45Release 'round45-production-server.exe'
    } elseif ($Profile -eq 'Round52') {
        $BinaryPath = Join-Path $round52Release 'round52-production-server.exe'
    } elseif ($collect) {
        $BinaryPath = Join-Path $round53Release 'round53-diagnostic-server.exe'
    } elseif ($Profile -in 'Performance', 'Experiment') {
        $BinaryPath = Join-Path $round53Release 'round53-performance-server.exe'
    } else {
        $BinaryPath = Join-Path $round53Release 'round53-production-server.exe'
    }
}
$ConfigPath = (Resolve-Path -LiteralPath $ConfigPath).Path
$DataPath = (Resolve-Path -LiteralPath $DataPath).Path
$BinaryPath = (Resolve-Path -LiteralPath $BinaryPath).Path
$env:SLRUSTED_MONITOR_TELEMETRY = $TelemetryAddress
if ($collect) {
    $env:SLRUSTED_RAPIER_PROFILE = '1'
    $runName = '{0:yyyyMMdd-HHmmssfff}-{1}' -f (Get-Date), $PID
    $env:SLRUSTED_PROFILE_OUT = Join-Path ([System.IO.Path]::GetFullPath($ProfilePath)) $runName
}
Write-Host "Profile: $Profile`nBinary: $BinaryPath`nTOML: $ConfigPath`nData: $DataPath`nDiagnostic: $collect`nTelemetry: $TelemetryAddress"
$serverArgs = @('--config', $ConfigPath, '--data', $DataPath)
if ($Tickrate) {
    $serverArgs += @('--tickrate', $Tickrate)
}
if ($Port) { $serverArgs += @('--port', $Port) }
if ($AppDataPath) { $serverArgs += @('-appdatapath', [System.IO.Path]::GetFullPath($AppDataPath)) }
if ($Offline) { $serverArgs += @('--offline', '--bind', '127.0.0.1') }
$logWriter = $null
if ($LogPath) {
    $resolvedLogPath = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($LogPath)
    $logWriter = [System.IO.StreamWriter]::new($resolvedLogPath, $true, [System.Text.UTF8Encoding]::new($false))
    $logWriter.AutoFlush = $true
}
Push-Location -LiteralPath $PSScriptRoot
$previousConsoleEncoding = [Console]::OutputEncoding
try {
    # Rust writes UTF-8; match the Windows console while the server is running.
    [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
    # Windows PowerShell wraps redirected native stderr in ErrorRecord. Keep it as log
    # text so that a caller can use Tee-Object without aborting at the first trace line.
    & {
        $ErrorActionPreference = 'Continue'
        $PSNativeCommandUseErrorActionPreference = $false
        & $BinaryPath @serverArgs 2>&1 | ForEach-Object {
            $line = if ($_ -is [System.Management.Automation.ErrorRecord]) { $_.Exception.Message } else { $_ }
            if ($null -ne $logWriter) { $logWriter.WriteLine([string]$line) }
            $line
        }
    }
    $serverExitCode = $LASTEXITCODE
} finally {
    if ($null -ne $logWriter) { $logWriter.Dispose() }
    [Console]::OutputEncoding = $previousConsoleEncoding
    Pop-Location
}
exit $serverExitCode
