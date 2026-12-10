@echo off
setlocal EnableExtensions

echo ============================================================
echo  LarpCity VR (larp-vr) - Drop-In Installer
echo ============================================================
echo.

set "PKG_DIR=%~dp0"
if "%PKG_DIR:~-1%"=="\" set "PKG_DIR=%PKG_DIR:~0,-1%"

if not exist "%PKG_DIR%\larp.exe" (
    echo ERROR: larp.exe not found next to this installer script.
    pause
    exit /b 1
)

set "TARGET=%~1"
if "%TARGET%"=="" (
    echo Drag and drop your existing LarpCity folder onto this script,
    echo or paste the full path to your LarpCity folder where larp.exe is located:
    echo.
    set /p "TARGET=LarpCity folder path: "
)
set "TARGET=%TARGET:"=%"
if "%TARGET:~-1%"=="\" set "TARGET=%TARGET:~0,-1%"

if not exist "%TARGET%\larp.exe" (
    echo.
    echo ERROR: Could not find larp.exe in "%TARGET%".
    echo Please select the folder where LarpCity is installed.
    pause
    exit /b 1
)

if /I "%TARGET%"=="%PKG_DIR%" (
    echo ERROR: Target folder is the same as the package folder.
    pause
    exit /b 1
)

echo Installing over: "%TARGET%"
echo.

if not exist "%TARGET%\larp.exe.bak" (
    echo Backing up original larp.exe -^> larp.exe.bak ...
    copy /Y "%TARGET%\larp.exe" "%TARGET%\larp.exe.bak" >nul
    if errorlevel 1 (
        echo ERROR: Failed to back up larp.exe. Make sure larp.exe is closed.
        pause
        exit /b 1
    )
) else (
    echo Existing backup larp.exe.bak found; keeping original backup.
)

echo Copying VR-enabled larp.exe ...
copy /Y "%PKG_DIR%\larp.exe" "%TARGET%\larp.exe" >nul
if errorlevel 1 (
    echo ERROR: Failed to copy larp.exe. Make sure larp.exe is not running.
    pause
    exit /b 1
)

echo Copying Launch-VR.cmd, Uninstall-VR.cmd, and VR-README.md ...
copy /Y "%PKG_DIR%\Launch-VR.cmd" "%TARGET%\Launch-VR.cmd" >nul
if exist "%PKG_DIR%\Uninstall-VR.cmd" copy /Y "%PKG_DIR%\Uninstall-VR.cmd" "%TARGET%\Uninstall-VR.cmd" >nul
if exist "%PKG_DIR%\VR-README.md" copy /Y "%PKG_DIR%\VR-README.md" "%TARGET%\VR-README.md" >nul
for %%D in (dlss fsr D3D12 shader-replace) do (
    if exist "%PKG_DIR%\%%D" (
        echo Copying %%D\ ...
        xcopy /E /I /Y /Q "%PKG_DIR%\%%D" "%TARGET%\%%D" >nul
    )
)

echo.
echo ============================================================
echo  Installation complete!
echo ============================================================
echo  To play in VR:
echo    1. Start SteamVR (or your OpenXR runtime) with your headset connected.
echo    2. Drag your GTA VI "Game" folder onto:
echo         "%TARGET%\Launch-VR.cmd"
echo       or run:
echo         "%TARGET%\Launch-VR.cmd" "D:\Path\To\Game"
echo.
echo  To play flat (non-VR): run larp.exe normally as before.
echo  To uninstall VR mod:   run "%TARGET%\Uninstall-VR.cmd".
echo.
echo  DLSS & Frame Generation (optional, RTX 40/50 + HAGS enabled):
echo    Place nvngx_dlss.dll and nvngx_dlssg.dll in "%TARGET%\dlss\"
echo    (or next to larp.exe, or set LARP_DLSS_PATH).
echo ============================================================
echo.
pause
