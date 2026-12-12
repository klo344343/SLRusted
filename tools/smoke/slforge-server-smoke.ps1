param(
    [string]$Binary = (Join-Path $PSScriptRoot '../../target/release/slrusted.exe'),
    [string]$Data = (Join-Path $PSScriptRoot '../../data'),
    [int]$StartupTimeoutSeconds = 120,
    [int]$RunSeconds = 5,
    [int]$LifecycleStartSeconds = 2,
    [string]$PluginHost,
    [string]$Nethost,
    [string]$PluginDirectory,
    [string]$BotBinary,
    [string]$ReloadPluginId,
    [string]$LoadPluginDirectory,
    [string]$ExpectedPluginLog,
    [switch]$ExpectedStaleHandles,
    [switch]$Reconnect
)

$ErrorActionPreference = 'Stop'
if ($ExpectedStaleHandles -and -not $ExpectedPluginLog) { throw 'ExpectedPluginLog is required for stale handle checks' }
if ($Reconnect -and (-not $BotBinary -or -not $ReloadPluginId -or -not $ExpectedPluginLog)) { throw 'Reconnect requires a bot, reload ID and plugin log' }
$binaryPath = (Resolve-Path -LiteralPath $Binary).Path
$dataPath = (Resolve-Path -LiteralPath $Data).Path
$botPath = if ($BotBinary) { (Resolve-Path -LiteralPath $BotBinary).Path } else { $null }
$runDir = Join-Path ([IO.Path]::GetTempPath()) ('slforge-smoke-' + [guid]::NewGuid())
New-Item -ItemType Directory -Path $runDir | Out-Null
$configPath = Join-Path $runDir 'slrusted.toml'
$appPath = Join-Path $runDir 'app'
$stdoutPath = Join-Path $runDir 'stdout.log'
$stderrPath = Join-Path $runDir 'stderr.log'
$settings = "[network]`nslots = 20`n[world]`nseed = 12345`n"
if ($PluginHost -or $PluginDirectory -or $Nethost) {
    if (-not $PluginHost -or -not $PluginDirectory -or -not $Nethost) { throw 'Plugin assembly, nethost and directory are required' }
    $hostPath = (Resolve-Path -LiteralPath $PluginHost).Path.Replace('\', '/')
    $nethostPath = (Resolve-Path -LiteralPath $Nethost).Path.Replace('\', '/')
    $pluginsPath = (Resolve-Path -LiteralPath $PluginDirectory).Path.Replace('\', '/')
    $settings += "`n[slforge]`nenabled = true`nhost = `"$hostPath`"`nnethost = `"$nethostPath`"`nplugins = `"$pluginsPath`"`n"
}
[IO.File]::WriteAllText($configPath, $settings)
$socket = [Net.Sockets.UdpClient]::new([Net.IPEndPoint]::new([Net.IPAddress]::Loopback, 0))
$port = $socket.Client.LocalEndPoint.Port
$socket.Close()

$process = $null
$stdout = $null
$stderr = $null
$readyAt = $null
$shutdownAt = $null
$bot = $null
$secondBot = $null
$startAt = [DateTimeOffset]::Now
$result = 'FAIL'
try {
    $info = [Diagnostics.ProcessStartInfo]::new()
    $info.FileName = $binaryPath
    # These paths are generated locally or resolved from existing paths; quote each argument.
    $info.Arguments = '--config "{0}" --bind 127.0.0.1 --offline --port {1} --data "{2}" -appdatapath "{3}"' -f $configPath, $port, $dataPath, $appPath
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardInput = $true
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    $stdout = [IO.FileStream]::new($stdoutPath, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::ReadWrite, 1)
    $stderr = [IO.FileStream]::new($stderrPath, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::ReadWrite, 1)
    $process = [Diagnostics.Process]::Start($info)
    $outCopy = $process.StandardOutput.BaseStream.CopyToAsync($stdout)
    $errCopy = $process.StandardError.BaseStream.CopyToAsync($stderr)
    $deadline = [Diagnostics.Stopwatch]::StartNew()
    while ($deadline.Elapsed.TotalSeconds -lt $StartupTimeoutSeconds) {
        if ($process.HasExited) { throw "Server exited before readiness: $($process.ExitCode)" }
        # The server reports the bound UDP endpoint only after initialization finishes.
        $output = Get-Content -Raw -LiteralPath $stdoutPath -ErrorAction SilentlyContinue
        if ($output -match 'Config files loaded from' -and $output -match ('listening on UDP 127\.0\.0\.1:' + $port + ' ')) {
            $readyAt = [DateTimeOffset]::Now
            $uptime = [Diagnostics.Stopwatch]::StartNew()
            break
        }
        Start-Sleep -Milliseconds 100
    }
    if ($null -eq $readyAt) { throw 'Server readiness timed out' }
    if ($PluginHost) {
        $childHost = @(Get-CimInstance Win32_Process -Filter "ParentProcessId = $($process.Id)" | Where-Object { $_.Name -eq 'dotnet.exe' })
        if ($childHost.Count -ne 0) { throw 'Managed host was started as a child process' }
    }
    if ($BotBinary) {
        $botInfo = [Diagnostics.ProcessStartInfo]::new()
        $botInfo.FileName = $botPath
        $botSeconds = if ($Reconnect) { $LifecycleStartSeconds + 4 } else { [Math]::Max(1, $RunSeconds - 1) }
        $botInfo.Arguments = 'join --data "{0}" --server 127.0.0.1:{1} --seconds {2}' -f $dataPath, $port, $botSeconds
        $botInfo.UseShellExecute = $false
        $botInfo.CreateNoWindow = $true
        $bot = [Diagnostics.Process]::Start($botInfo)
    }
    $reloadSent = $false
    $unloadSent = $false
    $loadSent = $false
    $secondReloadAt = $null
    while ($uptime.Elapsed.TotalSeconds -lt $RunSeconds) {
        if ($process.HasExited) { throw "Server exited during smoke test: $($process.ExitCode)" }
        if ($ReloadPluginId -and -not $reloadSent -and $uptime.Elapsed.TotalSeconds -ge $LifecycleStartSeconds) {
            $process.StandardInput.WriteLine("slforge reload $ReloadPluginId")
            $process.StandardInput.Flush()
            $reloadSent = $true
        }
        if ($Reconnect -and $reloadSent -and $null -eq $secondBot -and $bot.HasExited) {
            if ($bot.ExitCode -ne 0) { throw 'First bot failed' }
            $events = Get-Content -Raw -LiteralPath $ExpectedPluginLog -ErrorAction SilentlyContinue
            if ($events -and $events.Contains('leaving:')) {
                $botInfo.Arguments = 'join --data "{0}" --server 127.0.0.1:{1} --seconds 6' -f $dataPath, $port
                $secondBot = [Diagnostics.Process]::Start($botInfo)
            }
        }
        if ($Reconnect -and $null -ne $secondBot -and $null -eq $secondReloadAt) {
            $events = Get-Content -Raw -LiteralPath $ExpectedPluginLog -ErrorAction SilentlyContinue
            if ($events -and [regex]::Matches($events, '(?m)^joined:').Count -ge 2) {
                $process.StandardInput.WriteLine("slforge reload $ReloadPluginId")
                $process.StandardInput.Flush()
                $secondReloadAt = $uptime.Elapsed.TotalSeconds
            }
        }
        $unloadAt = if ($Reconnect) { if ($null -ne $secondReloadAt) { $secondReloadAt + 1 } else { [double]::PositiveInfinity } } else { $LifecycleStartSeconds + 1 }
        if ($ReloadPluginId -and -not $unloadSent -and $uptime.Elapsed.TotalSeconds -ge $unloadAt) {
            $process.StandardInput.WriteLine("slforge unload $ReloadPluginId")
            $process.StandardInput.Flush()
            $unloadSent = $true
        }
        $loadAt = if ($Reconnect) { if ($null -ne $secondReloadAt) { $secondReloadAt + 2 } else { [double]::PositiveInfinity } } else { $LifecycleStartSeconds + 2 }
        if ($LoadPluginDirectory -and -not $loadSent -and $uptime.Elapsed.TotalSeconds -ge $loadAt) {
            $process.StandardInput.WriteLine("slforge load $LoadPluginDirectory")
            $process.StandardInput.Flush()
            $loadSent = $true
        }
        Start-Sleep -Milliseconds 50
    }
    $shutdownAt = [DateTimeOffset]::Now
    $process.StandardInput.WriteLine('quit')
    $process.StandardInput.Flush()
    if (-not $process.WaitForExit(15000)) { throw 'Graceful shutdown timed out' }
    if ($process.ExitCode -ne 0) { throw "Server exit code: $($process.ExitCode)" }
    if ($null -ne $bot -and (-not $bot.WaitForExit(20000) -or $bot.ExitCode -ne 0)) { throw 'Bot did not exit successfully' }
    if ($Reconnect -and ($null -eq $secondBot -or -not $secondBot.WaitForExit(20000) -or $secondBot.ExitCode -ne 0)) { throw 'Second bot did not exit successfully' }
    if ($ExpectedPluginLog) {
        $pluginLog = Get-Content -Raw -LiteralPath $ExpectedPluginLog
        foreach ($event in @('added:', 'joined:', 'leaving:')) {
            if (-not $pluginLog.Contains($event)) { throw "Missing plugin event: $event" }
        }
        if ($ExpectedStaleHandles -and
            (-not $pluginLog.Contains('stale-player-ok') -or
             -not $pluginLog.Contains('stale-object-ok') -or
             $pluginLog.Contains('stale-player-fail') -or
             $pluginLog.Contains('stale-object-fail'))) {
            throw 'Stale player/object handle verification failed'
        }
        if ($Reconnect -and ([regex]::Matches($pluginLog, '(?m)^joined:').Count -lt 2 -or
            [regex]::Matches($pluginLog, '(?m)^leaving:').Count -lt 2 -or
            [regex]::Matches($pluginLog, '(?m)^handles-captured').Count -lt 2)) {
            throw 'Reconnect did not complete both joins, departures and handle captures'
        }
        if ([regex]::Matches($pluginLog, '(?m)^enabled\r?$').Count -lt 3 -or
            [regex]::Matches($pluginLog, '(?m)^disabled\r?$').Count -lt 3) {
            throw 'Plugin lifecycle did not complete reload, unload, load and shutdown'
        }
    }
    $result = 'PASS'
} catch {
    Write-Error -ErrorRecord $_ -ErrorAction Continue
} finally {
    if ($null -ne $process -and -not $process.HasExited) {
        # Request graceful shutdown; do not forcibly stop a process without permission.
        try {
            $process.StandardInput.WriteLine('quit')
            $process.StandardInput.Flush()
            if (-not $process.WaitForExit(15000)) { Write-Warning "Server process $($process.Id) did not exit" }
        } catch { Write-Warning "Could not request server shutdown: $_" }
    }
    if ($null -ne $process) {
        if ($process.HasExited -and $null -ne $outCopy) { $null = $outCopy.GetAwaiter().GetResult() }
        if ($process.HasExited -and $null -ne $errCopy) { $null = $errCopy.GetAwaiter().GetResult() }
    }
    if ($null -ne $stdout) { $stdout.Dispose() }
    if ($null -ne $stderr) { $stderr.Dispose() }
    $endAt = [DateTimeOffset]::Now
    [ordered]@{
        result = $result; binary = $binaryPath; data = $dataPath; config = $configPath
        pid = if ($null -ne $process) { $process.Id } else { $null }; port = $port
        started = $startAt.ToString('o'); ready = if ($readyAt) { $readyAt.ToString('o') } else { $null }
        shutdown = if ($shutdownAt) { $shutdownAt.ToString('o') } else { $null }
        ended = $endAt.ToString('o'); exit_code = if ($null -ne $process -and $process.HasExited) { $process.ExitCode } else { $null }
        stdout = $stdoutPath; stderr = $stderrPath
    } | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $runDir 'report.json')
    Write-Output "Smoke $result; report: $(Join-Path $runDir 'report.json')"
}
if ($result -ne 'PASS') { exit 1 }
