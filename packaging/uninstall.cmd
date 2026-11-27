@echo off
chcp 65001 >nul
setlocal
set "MIRA=%LOCALAPPDATA%\Mira\mira.exe"
if not exist "%MIRA%" set "MIRA=%~dp0Mira.exe"
if not exist "%MIRA%" (
  echo Mira is not installed.
  pause
  exit /b 1
)
"%MIRA%" --uninstall --quiet
pause
