@echo off
setlocal EnableExtensions

set "DIR=%~dp0"
if "%DIR:~-1%"=="\" set "DIR=%DIR:~0,-1%"

if not exist "%DIR%\larp.exe.bak" (
    echo ERROR: No backup larp.exe.bak found in "%DIR%".
    pause
    exit /b 1
)

echo Restoring original LarpCity larp.exe ...
move /Y "%DIR%\larp.exe.bak" "%DIR%\larp.exe" >nul
if errorlevel 1 (
    echo ERROR: Failed to restore larp.exe. Make sure larp.exe is closed.
    pause
    exit /b 1
)

if exist "%DIR%\Launch-VR.cmd" del /Q "%DIR%\Launch-VR.cmd"
if exist "%DIR%\VR-README.md" del /Q "%DIR%\VR-README.md"

echo.
echo Original LarpCity larp.exe restored!
pause
