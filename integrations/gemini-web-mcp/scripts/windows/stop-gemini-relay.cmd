@echo off
setlocal
for %%I in ("%~dp0..\..") do set "REPO_ROOT=%%~fI"
powershell -NoProfile -ExecutionPolicy Bypass -Command ^
  "Get-CimInstance Win32_Process -Filter \"Name='node.exe'\" -ErrorAction SilentlyContinue | Where-Object { $_.CommandLine -like '*cdp-wsl-relay.mjs*' } | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue; Write-Host ('Stopped relay PID ' + $_.ProcessId) }; $pf = Join-Path '%REPO_ROOT%' 'relay.pid'; if (Test-Path $pf) { Remove-Item $pf -Force -ErrorAction SilentlyContinue }"
pause
