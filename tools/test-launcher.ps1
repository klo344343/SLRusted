param([string]$Launcher = (Join-Path $PSScriptRoot '..\Start-SLRusted.ps1'))

$ErrorActionPreference = 'Stop'
$launcherPath = (Resolve-Path -LiteralPath $Launcher).Path
$fixture = Join-Path ([System.IO.Path]::GetTempPath()) ("slrusted-launcher-" + [guid]::NewGuid())
New-Item -ItemType Directory -Path $fixture | Out-Null
$probe = Join-Path $fixture 'probe.cmd'
$runner = Join-Path $fixture 'run.ps1'
$teeLog = Join-Path $fixture 'tee.log'
$utf8Log = Join-Path $fixture 'utf8.log'

try {
    # Encode the command, so the Cyrillic text reaches Windows PowerShell 5.1 independently of
    # the fixture file's code page. The only output is from the native child process.
    $probeCommand = @'
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
[Console]::WriteLine('before stderr')
[Console]::Error.WriteLine((-join ([char]0x0422, [char]0x0435, [char]0x0441, [char]0x0442)))
Start-Sleep -Milliseconds 100
[Console]::WriteLine('after stderr')
exit ([int]$env:SLRUSTED_LAUNCHER_PROBE_EXIT)
'@
    $encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($probeCommand))
    Set-Content -LiteralPath $probe -Encoding ascii -Value @('@echo off',
        "powershell.exe -NoProfile -EncodedCommand $encoded", 'exit /b %errorlevel%')
    Set-Content -LiteralPath $runner -Encoding ascii -Value @'
param($Launcher, $Probe, $TeeLog, $Utf8Log, $ExitCode)
$ErrorActionPreference = 'Stop'
$env:SLRUSTED_LAUNCHER_PROBE_EXIT = $ExitCode
if (Get-Variable PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
    $PSNativeCommandUseErrorActionPreference = $true
}
& $Launcher -BinaryPath $Probe -LogPath $Utf8Log 2>&1 | Tee-Object -FilePath $TeeLog
exit $LASTEXITCODE
'@
    $expectedDiagnostic = -join ([char]0x0422, [char]0x0435, [char]0x0441, [char]0x0442)
    foreach ($edition in 'powershell.exe', 'pwsh.exe') {
        $shell = Get-Command $edition -ErrorAction SilentlyContinue
        if (-not $shell) { Write-Output "SKIP $edition (not installed)"; continue }
        foreach ($expectedCode in 0, 101) {
            [IO.File]::WriteAllText($utf8Log, '')
            & $shell.Source -NoProfile -File $runner $launcherPath $probe $teeLog $utf8Log $expectedCode | Out-Null
            if ($LASTEXITCODE -ne $expectedCode) { throw "$edition expected exit $expectedCode, got $LASTEXITCODE" }
            $log = [IO.File]::ReadAllLines($utf8Log, [Text.UTF8Encoding]::new($false, $true))
            $tee = @(Get-Content -LiteralPath $teeLog)
            foreach ($line in 'before stderr', $expectedDiagnostic, 'after stderr') {
                if ($log -notcontains $line -or $tee -notcontains $line) { throw "$edition lost expected output: $line" }
            }
            Write-Output "PASS $edition, native exit $expectedCode"
        }
    }
} finally {
    foreach ($file in $probe, $runner, $teeLog, $utf8Log) {
        if (Test-Path -LiteralPath $file) { Remove-Item -LiteralPath $file }
    }
    Remove-Item -LiteralPath $fixture
}
