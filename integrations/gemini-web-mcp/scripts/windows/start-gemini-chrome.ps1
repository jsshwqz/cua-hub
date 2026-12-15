param(
    [string]$ProfileDir = "",
    [int]$CdpPort = 9222,
    [int]$RelayPort = 9223,
    [string]$StartUrl = "https://gemini.google.com/app"
)

$ErrorActionPreference = "Stop"
$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$RepoRoot = Split-Path -Parent (Split-Path -Parent $ScriptDir)
if (-not $ProfileDir) { $ProfileDir = Join-Path $RepoRoot "chrome-profile" }
$LogDir = Join-Path $RepoRoot "logs"
$IpcDir = Join-Path $RepoRoot "ipc"
New-Item -ItemType Directory -Force -Path $LogDir | Out-Null
New-Item -ItemType Directory -Force -Path $IpcDir | Out-Null
New-Item -ItemType Directory -Force -Path $ProfileDir | Out-Null

function Test-CdpListening([int]$Port) {
    try {
        $resp = Invoke-RestMethod -Uri "http://127.0.0.1:$Port/json/version" -TimeoutSec 2
        return [bool]$resp.Browser
    } catch {
        return $false
    }
}

Write-Host "[1/2] Checking Chrome CDP on 127.0.0.1:$CdpPort ..."
if (Test-CdpListening -Port $CdpPort) {
    Write-Host "  -> Chrome CDP is already listening on 127.0.0.1:$CdpPort (reusing existing window)." -ForegroundColor Green
} else {
    $chromeCandidates = @(
        "C:\Program Files\Google\Chrome\Application\chrome.exe",
        "C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
        "$env:LOCALAPPDATA\Google\Chrome\Application\chrome.exe",
        "C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        "C:\Program Files\Microsoft\Edge\Application\msedge.exe"
    )
    $browserExe = $chromeCandidates | Where-Object { Test-Path $_ } | Select-Object -First 1
    if (-not $browserExe) {
        throw "Could not find Chrome or Edge executable."
    }

    Write-Host "  -> Launching $browserExe with profile: $ProfileDir"
    $chromeArgs = @(
        "--remote-debugging-port=$CdpPort",
        "--user-data-dir=$ProfileDir",
        "--no-first-run",
        "--no-default-browser-check",
        $StartUrl
    )
    Start-Process -FilePath $browserExe -ArgumentList $chromeArgs | Out-Null

    $ready = $false
    for ($i = 0; $i -lt 20; $i++) {
        Start-Sleep -Milliseconds 500
        if (Test-CdpListening -Port $CdpPort) { $ready = $true; break }
    }
    if (-not $ready) {
        Write-Host "  -> WARNING: Chrome started, but 127.0.0.1:$CdpPort did not respond yet." -ForegroundColor Yellow
    } else {
        Write-Host "  -> Chrome CDP is ready on 127.0.0.1:$CdpPort." -ForegroundColor Green
    }
}

Write-Host "[2/2] Checking WSL2 CDP relay (TCP $RelayPort + IPC) -> 127.0.0.1:$CdpPort ..."
$HeartbeatFile = Join-Path $IpcDir "heartbeat.json"
$PidFile = Join-Path $RepoRoot "relay.pid"
$NeedRestartRelay = $true
if ((Test-CdpListening -Port $RelayPort) -and (Test-Path $HeartbeatFile)) {
    $hbAge = (Get-Date) - (Get-Item $HeartbeatFile).LastWriteTime
    if ($hbAge.TotalSeconds -lt 15) {
        $NeedRestartRelay = $false
        Write-Host "  -> Relay (TCP + IPC) is already running." -ForegroundColor Green
    }
}
if ($NeedRestartRelay) {
    Get-CimInstance Win32_Process -Filter "Name='node.exe'" -ErrorAction SilentlyContinue |
        Where-Object { $_.CommandLine -like '*cdp-wsl-relay.mjs*' } |
        ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
    if (Test-Path $PidFile) { Remove-Item $PidFile -Force -ErrorAction SilentlyContinue }
    Start-Sleep -Milliseconds 300

    $nodeCmd = Get-Command node.exe -ErrorAction SilentlyContinue
    if (-not $nodeCmd) {
        Write-Host "  -> node.exe not found on Windows PATH (skipping WSL2 relay; Windows native agents can still use 127.0.0.1:$CdpPort directly)." -ForegroundColor Yellow
    } else {
        $relayScript = Join-Path $ScriptDir "cdp-wsl-relay.mjs"
        $outLog = Join-Path $LogDir "relay.out.log"
        $errLog = Join-Path $LogDir "relay.err.log"
        $env:CDP_TARGET_PORT = "$CdpPort"
        $env:CDP_RELAY_PORT = "$RelayPort"
        $env:CDP_IPC_DIR = $IpcDir
        $env:CDP_PID_FILE = $PidFile

        Start-Process -FilePath $nodeCmd.Source `
            -ArgumentList @("`"$relayScript`"") `
            -WorkingDirectory $RepoRoot `
            -WindowStyle Hidden `
            -RedirectStandardOutput $outLog `
            -RedirectStandardError $errLog | Out-Null

        Start-Sleep -Milliseconds 1000
        if (Test-Path $HeartbeatFile) {
            Write-Host "  -> WSL2 CDP relay (TCP $RelayPort + IPC) started." -ForegroundColor Green
        } else {
            Write-Host "  -> WARNING: Relay did not start cleanly. Check $errLog" -ForegroundColor Yellow
        }
    }
}

Write-Host ""
Write-Host "Ready! Run 'node bin/gemini-web-mcp.mjs doctor' to verify connectivity." -ForegroundColor Cyan
