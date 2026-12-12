param(
    [ValidateSet('Recommended', 'Performance', 'Experiment', 'Diagnostic', 'Safe', 'Sequential', 'Round45', 'Round52')][string]$Profile = 'Recommended',
    [string]$ConfigPath,
    [string]$BinaryPath,
    [ValidateSet('ru', 'en')][string]$Language = 'ru',
    [string]$Telemetry = 'http://127.0.0.1:9700/v1/snapshot',
    [switch]$Check,
    [switch]$Json
)

$ErrorActionPreference = 'Stop'
if (-not $BinaryPath) {
    $BinaryPath = if ($Profile -eq 'Round45') {
        'D:\SLRusted-night\18-round45-final-target\release\sl-monitor.exe'
    } elseif ($Profile -eq 'Round52') {
        Join-Path $PSScriptRoot 'target\round52\release\sl-monitor.exe'
    } else {
        Join-Path $PSScriptRoot 'target\round53\release\sl-monitor.exe'
    }
}
if (-not $ConfigPath) {
    $preset = switch ($Profile) {
        'Performance' { 'performance' }
        { $_ -in 'Experiment', 'Diagnostic' } { 'experiment' }
        default { 'recommended' }
    }
    $ConfigPath = Join-Path $PSScriptRoot "configs\round45-$preset.toml"
}
$ConfigPath = (Resolve-Path -LiteralPath $ConfigPath).Path
$BinaryPath = (Resolve-Path -LiteralPath $BinaryPath).Path
$summary = "Profile: $Profile`nMonitor: $BinaryPath`nTOML: $ConfigPath`nTelemetry: $Telemetry"
if ($Json) { [Console]::Error.WriteLine($summary) } else { Write-Host $summary }
$monitorArgs = @('--config', $ConfigPath, '--telemetry', $Telemetry, '--lang', $Language)
if ($Check -or $Json) { $monitorArgs += '--check' }
if ($Json) { $monitorArgs += '--json' }
& $BinaryPath @monitorArgs
exit $LASTEXITCODE
