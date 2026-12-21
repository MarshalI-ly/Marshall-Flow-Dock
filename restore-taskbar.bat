@echo off
rem Brings the normal Windows taskbar back (use this if Marshall Flow ever crashes and leaves it hidden).
taskkill /f /im marshall-flow.exe >nul 2>&1
taskkill /f /im MarshallFlow.exe >nul 2>&1
if exist "%LOCALAPPDATA%\Programs\MarshallFlow\MarshallFlow.exe" (
  "%LOCALAPPDATA%\Programs\MarshallFlow\MarshallFlow.exe" --restore
) else (
  target\release\marshall-flow.exe --restore
)
echo Taskbar restored.
timeout /t 3 >nul
