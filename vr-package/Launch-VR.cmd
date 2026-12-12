@echo off
setlocal EnableExtensions

:: LarpCity VR PCVR Launcher (larp-vr — OpenXR + D3D12 Stereoscopic VR)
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
set "SAVED_LOCAL=%LARP_DIR%\game_path.txt"
set "SAVED_GLOBAL=%LOCALAPPDATA%\larp\game_path.txt"

if "%GAME_DIR%"=="" (
    if exist "%LARP_DIR%\Game\game_scarlett_master.exe" (
        set "GAME_DIR=%LARP_DIR%\Game"
    ) else if exist "%LARP_DIR%\game_scarlett_master.exe" (
        set "GAME_DIR=%LARP_DIR%"
    )
)
if "%GAME_DIR%"=="" if exist "%SAVED_LOCAL%" (
    for /f "usebackq delims=" %%I in ("%SAVED_LOCAL%") do if not defined GAME_DIR set "GAME_DIR=%%I"
)
if "%GAME_DIR%"=="" if exist "%SAVED_GLOBAL%" (
    for /f "usebackq delims=" %%I in ("%SAVED_GLOBAL%") do if not defined GAME_DIR set "GAME_DIR=%%I"
)
if "%GAME_DIR%"=="" (
    echo Drag and drop your "Game" files folder ^(or game_scarlett_master.exe^) onto Launch-VR.cmd,
    echo or paste its path below. Your path will be saved automatically for future 1-click launches.
    set /p "GAME_DIR=Path to Game folder or game_scarlett_master.exe: "
)
:: Strip surrounding quotes, trailing spaces, and trailing backslash
set "GAME_DIR=%GAME_DIR:"=%"
for /f "tokens=* delims= " %%A in ("%GAME_DIR%") do set "GAME_DIR=%%A"
:trim_tail
if not "%GAME_DIR%"=="" if "%GAME_DIR:~-1%"==" " (
    set "GAME_DIR=%GAME_DIR:~0,-1%"
    goto :trim_tail
)
if not "%GAME_DIR%"=="" if "%GAME_DIR:~-1%"=="\" set "GAME_DIR=%GAME_DIR:~0,-1%"

:: If user pasted the full path to game_scarlett_master.exe, use its parent folder
for %%F in ("%GAME_DIR%") do (
    if /i "%%~nxF"=="game_scarlett_master.exe" set "GAME_DIR=%%~dpF"
)
if not "%GAME_DIR%"=="" if "%GAME_DIR:~-1%"=="\" set "GAME_DIR=%GAME_DIR:~0,-1%"

:: If user dropped the outer game folder containing a "Game" subfolder, descend automatically
if not exist "%GAME_DIR%\game_scarlett_master.exe" (
    if exist "%GAME_DIR%\Game\game_scarlett_master.exe" (
        set "GAME_DIR=%GAME_DIR%\Game"
    )
)

if not exist "%GAME_DIR%\game_scarlett_master.exe" (
    echo ERROR: Could not find game_scarlett_master.exe in "%GAME_DIR%".
    echo Usage: Launch-VR.cmd "D:\Path\To\Game"
    if exist "%SAVED_LOCAL%" del "%SAVED_LOCAL%" >nul 2>&1
    if exist "%SAVED_GLOBAL%" del "%SAVED_GLOBAL%" >nul 2>&1
    pause
    exit /b 1
)

:: Remember the dump folder locally AND in %LOCALAPPDATA%\larp\game_path.txt (persists across updates!)
(echo(%GAME_DIR%)>"%SAVED_LOCAL%" 2>nul
if not exist "%LOCALAPPDATA%\larp" mkdir "%LOCALAPPDATA%\larp" >nul 2>&1
(echo(%GAME_DIR%)>"%SAVED_GLOBAL%" 2>nul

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

:: Prevent the title's 30s hang watchdog from killing first-time shader compilation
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

:: Console profile & graphics defaults (Console Profile is controlled via F10 -> VR -> Console Profile;
:: defaults to Xbox Series X unless overridden here with LARP_CONSOLE=series-s / series-x)
set "CONSOLE_ARG="
if defined LARP_CONSOLE set "CONSOLE_ARG=--console %LARP_CONSOLE%"
:: Texture detail is controlled via settings.ini / F10 -> Picture -> Texture detail
:: (override here with LARP_TEXTURE_DETAIL=full / 1 level down / 2 levels down if desired)
if not defined LARP_FRAME_RATE set "LARP_FRAME_RATE=60"

echo ============================================================
echo  LarpCity PCVR (larp-vr / VIVR baseline + OpenXR D3D12)
echo ============================================================
echo  Larp Dir  : %LARP_DIR%
echo  Game Dir  : %GAME_DIR%
if defined LARP_CONSOLE (
    echo  Console   : %LARP_CONSOLE% ^(env override^)
) else (
    echo  Console   : Auto ^(F10 -^> VR -^> Console Profile, default Series X^)
)
echo  FPS Cap   : %LARP_FRAME_RATE% fps
echo  D-Pad     : Right Thumbrest ^(or A+B Touch^) + Left Stick
echo  Recenter  : F8 or LB+RB+Y ^(VR: Left Grip + Right Grip + Y^)
echo  VR Menu   : F10 or View+Menu ^(VR: Left Grip + Right Grip + X^)
echo  FirstPers : F7
echo ============================================================
echo.

if not defined RUST_LOG set "RUST_LOG=warn,larp_gpu::vr=info"

pushd "%LARP_DIR%"
"%LARP_EXE%" run "%GAME_DIR%\game_scarlett_master.exe" %CONSOLE_ARG% --execute
set "RC=%ERRORLEVEL%"
popd
if not "%RC%"=="0" (
    echo.
    echo larp exited with code %RC%. See %LOCALAPPDATA%\larp\vr.log for details.
    pause
)
exit /b %RC%
