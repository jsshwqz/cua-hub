@echo off
setlocal
for %%I in ("%~dp0..\..") do set "REPO_ROOT=%%~fI"
set "PROFILE_DIR=%REPO_ROOT%\chrome-profile"
if not exist "%PROFILE_DIR%" mkdir "%PROFILE_DIR%"

set "CHROME_EXE="
if exist "C:\Program Files\Google\Chrome\Application\chrome.exe" set "CHROME_EXE=C:\Program Files\Google\Chrome\Application\chrome.exe"
if not defined CHROME_EXE if exist "C:\Program Files (x86)\Google\Chrome\Application\chrome.exe" set "CHROME_EXE=C:\Program Files (x86)\Google\Chrome\Application\chrome.exe"
if not defined CHROME_EXE if exist "%LOCALAPPDATA%\Google\Chrome\Application\chrome.exe" set "CHROME_EXE=%LOCALAPPDATA%\Google\Chrome\Application\chrome.exe"
if not defined CHROME_EXE if exist "C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe" set "CHROME_EXE=C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"

if not defined CHROME_EXE (
  echo Chrome/Edge executable not found.
  pause
  exit /b 1
)

echo Launching normal Chrome WITHOUT remote debugging flags (avoids Google OAuth login loop)...
echo Profile: %PROFILE_DIR%
echo.
echo [1] Sign in to https://gemini.google.com/app
echo [2] Confirm your avatar/history appears, then close this Chrome window normally
echo [3] Run start-gemini-chrome.cmd to enable CDP with the saved login session
echo.
start "" "%CHROME_EXE%" --user-data-dir="%PROFILE_DIR%" --no-first-run --no-default-browser-check "https://gemini.google.com/app"
pause
