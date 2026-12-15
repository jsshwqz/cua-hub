@echo off
setlocal
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0start-gemini-chrome.ps1" %*
echo.
pause
