@echo off
chcp 65001 >nul
cd /d "%~dp0"
echo.
echo   Mira - minimal image viewer
echo   Installing to %LOCALAPPDATA%\Mira ...
echo.
"%~dp0Mira.exe" --install --quiet
if errorlevel 1 (
  echo.
  echo   Installation failed.
) else (
  echo.
  echo   Done. Launch Mira from the Start menu,
  echo   or right-click an image and choose "Open with Mira".
)
echo.
pause
