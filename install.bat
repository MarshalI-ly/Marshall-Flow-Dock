@echo off
setlocal
cd /d "%~dp0"
echo.
echo  Marshall Flow installer
echo  Building (first time takes a few minutes)...
echo.
taskkill /f /im marshall-flow.exe >nul 2>&1
timeout /t 1 /nobreak >nul
cargo build --release
if errorlevel 1 (
  echo.
  echo  Build failed. Copy the red text above and send it to Claude.
  pause
  exit /b 1
)

set "DEST=%LOCALAPPDATA%\Programs\MarshallFlow"
if not exist "%DEST%" mkdir "%DEST%"
copy /y "target\release\marshall-flow.exe" "%DEST%\MarshallFlow.exe" >nul
copy /y "assets\MarshallFlow.ico" "%DEST%\MarshallFlow.ico" >nul
copy /y "restore-taskbar.bat" "%DEST%\restore-taskbar.bat" >nul

powershell -NoProfile -Command "$w=New-Object -ComObject WScript.Shell; foreach($d in @([Environment]::GetFolderPath('Programs'),[Environment]::GetFolderPath('Desktop'))){ $s=$w.CreateShortcut($d+'\Marshall Flow.lnk'); $s.TargetPath='%DEST%\MarshallFlow.exe'; $s.IconLocation='%DEST%\MarshallFlow.ico'; $s.WorkingDirectory='%DEST%'; $s.Save() }"

echo.
echo  Installed to %DEST%
echo  Shortcuts added to your Desktop and Start menu.
echo  Starting Marshall Flow...
start "" "%DEST%\MarshallFlow.exe"
echo.
echo  Done. You can close this window.
echo  Tip: right-click the dock and tick "Start with Windows".
timeout /t 6 >nul
