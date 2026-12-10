@echo off
setlocal EnableExtensions

:: GTA VI PCVR Launcher (larp-vr — OpenXR + D3D12 Stereoscopic VR)
:: Make sure SteamVR (or your active OpenXR runtime) is running and your headset is connected!

set "LARP_DIR=%~dp0"
if "%LARP_DIR:~-1%"=="\" set "LARP_DIR=%LARP_DIR:~0,-1%"

set "LARP_EXE=%LARP_DIR%\larp.exe"
if not exist "%LARP_EXE%" (
    echo ERROR: larp.exe not found in "%LARP_DIR%".
    echo Please run Install-Over-LarpCity.cmd or place Launch-VR.cmd inside your LarpCity folder.
    pause
    exit /b 1
)

set "GAME_DIR=%~1"
if "%GAME_DIR%"=="" (
    if exist "%LARP_DIR%\Game\game_scarlett_master.exe" (
        set "GAME_DIR=%LARP_DIR%\Game"
    ) else if exist "%LARP_DIR%\game_scarlett_master.exe" (
        set "GAME_DIR=%LARP_DIR%"
    ) else if exist "%LARP_DIR%\game_path.txt" (
        set /p "GAME_DIR="<"%LARP_DIR%\game_path.txt"
    )
)
if "%GAME_DIR%"=="" (
    echo Drag and drop your GTA VI "Game" dump folder onto Launch-VR.cmd, or enter its path below.
    echo (Your path will be saved to game_path.txt for future 1-click launches.)
    set /p "GAME_DIR=Path to folder containing game_scarlett_master.exe: "
)
:: Strip surrounding quotes and trailing backslash if pasted
set "GAME_DIR=%GAME_DIR:"=%"
if "%GAME_DIR:~-1%"=="\" set "GAME_DIR=%GAME_DIR:~0,-1%"

:: If user dropped the outer GTA folder containing a "Game" subfolder, descend automatically
if not exist "%GAME_DIR%\game_scarlett_master.exe" (
    if exist "%GAME_DIR%\Game\game_scarlett_master.exe" (
        set "GAME_DIR=%GAME_DIR%\Game"
    )
)

if not exist "%GAME_DIR%\game_scarlett_master.exe" (
    echo ERROR: Could not find game_scarlett_master.exe in "%GAME_DIR%".
    echo Usage: Launch-VR.cmd "D:\Path\To\Game"
    if exist "%LARP_DIR%\game_path.txt" del "%LARP_DIR%\game_path.txt"
    pause
    exit /b 1
)

:: Remember the dump folder for future 1-click launches
>"%LARP_DIR%\game_path.txt" echo %GAME_DIR%

:: Bundled replacement shaders & upscaler runtimes (no separate LarpCity/VODKA install needed)
if not defined LARP_SHADER_REPLACE (
    if exist "%LARP_DIR%\shader-replace" (
        set "LARP_SHADER_REPLACE=%LARP_DIR%\shader-replace"
    ) else if exist "%LARP_DIR%\shaders\replace" (
        set "LARP_SHADER_REPLACE=%LARP_DIR%\shaders\replace"
    )
)
if not defined LARP_DLSS_PATH (
    if exist "%LARP_DIR%\dlss" set "LARP_DLSS_PATH=%LARP_DIR%\dlss"
)
if not defined LARP_FSR_PATH (
    if exist "%LARP_DIR%\fsr" set "LARP_FSR_PATH=%LARP_DIR%\fsr"
)

:: Prevent GTA's 30s hang watchdog from killing first-time shader compilation
if not defined LARP_TITLE_WATCHDOG set "LARP_TITLE_WATCHDOG=0"

:: Core VR settings (all live-tunable in F10 -> VR)
set "LARP_VR=1"
if not defined LARP_VR_IPD set "LARP_VR_IPD=63.0"
if not defined LARP_VR_HEAD set "LARP_VR_HEAD=1"
if not defined LARP_VR_WORLD_SCALE set "LARP_VR_WORLD_SCALE=1.0"
if not defined LARP_VR_EYE_SCALE set "LARP_VR_EYE_SCALE=1.0"
if not defined LARP_VR_MAX_EYE set "LARP_VR_MAX_EYE=3600"
if not defined LARP_VR_FOV_SCALE set "LARP_VR_FOV_SCALE=1.00"
if not defined LARP_VR_HEAD_GAIN set "LARP_VR_HEAD_GAIN=1.50"
if not defined LARP_VR_ATW_MS set "LARP_VR_ATW_MS=35"
if not defined LARP_VR_SHARP set "LARP_VR_SHARP=0.3"
if not defined LARP_VR_CAP set "LARP_VR_CAP=128"
if not defined LARP_VR_FILL set "LARP_VR_FILL=mirror"
if not defined LARP_VR_EDGE_FADE set "LARP_VR_EDGE_FADE=3.0"
if not defined LARP_VR_GAMMA set "LARP_VR_GAMMA=1.0"
if not defined LARP_VR_FOV set "LARP_VR_FOV=auto"

:: Console profile & graphics defaults (Xbox Series X)
if not defined LARP_CONSOLE set "LARP_CONSOLE=series-x"
if not defined LARP_TEXTURE_DETAIL set "LARP_TEXTURE_DETAIL=full"
if not defined LARP_FRAME_RATE set "LARP_FRAME_RATE=60"

echo ============================================================
echo  GTA VI PCVR (larp-vr / VIVR baseline + OpenXR D3D12)
echo ============================================================
echo  Larp Dir  : %LARP_DIR%
echo  Game Dir  : %GAME_DIR%
echo  Console   : %LARP_CONSOLE%
echo  IPD       : %LARP_VR_IPD% mm (0 = flat 2D)
echo  Zoom      : %LARP_VR_FOV_SCALE%x  ^|  Turn: %LARP_VR_HEAD_GAIN%x  ^|  ATW: %LARP_VR_ATW_MS% ms
echo  D-Pad     : Right Thumbrest + Left Stick
echo  Recenter  : F8 or LB+RB+Y (VR: Right Thumbrest + Y)
echo  VR Menu   : F10 or View+Menu (VR: Right Thumbrest + X)
echo  FirstPers : F7
echo ============================================================
echo.

if not defined RUST_LOG set "RUST_LOG=warn,larp_gpu::vr=info"

pushd "%LARP_DIR%"
"%LARP_EXE%" run "%GAME_DIR%\game_scarlett_master.exe" --console %LARP_CONSOLE% --execute
set "RC=%ERRORLEVEL%"
popd
if not "%RC%"=="0" (
    echo.
    echo larp exited with code %RC%. See %LOCALAPPDATA%\larp\vr.log for details.
    pause
)
exit /b %RC%
