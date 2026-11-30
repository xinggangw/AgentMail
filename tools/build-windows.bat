@echo off
rem AgentMail Windows one-shot build (produces the NSIS installer).
rem Run in cmd / PowerShell. Locates VS Build Tools via vswhere (fallback:
rem standard install dirs; or set VS to the BuildTools root beforehand) and
rem initializes the MSVC environment first - in Git Bash, Git link.exe would
rem otherwise shadow the MSVC linker. Keep this file ASCII-only: cmd.exe
rem misreads UTF-8 comments under non-UTF-8 codepages.
setlocal enabledelayedexpansion
if not defined VS (
  set "VSWHERE=%ProgramFiles(x86)%\Microsoft Visual Studio\Installer\vswhere.exe"
  if exist "!VSWHERE!" for /f "usebackq tokens=*" %%i in (`"!VSWHERE!" -latest -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath`) do set "VS=%%i"
)
if not defined VS if exist "%ProgramFiles%\Microsoft Visual Studio\2022\BuildTools" set "VS=%ProgramFiles%\Microsoft Visual Studio\2022\BuildTools"
if not defined VS if exist "%ProgramFiles(x86)%\Microsoft Visual Studio\2022\BuildTools" set "VS=%ProgramFiles(x86)%\Microsoft Visual Studio\2022\BuildTools"
if not defined VS (echo No VS Build Tools with C++ workload found - install it or set VS to its root directory ^& exit /b 1)
call "!VS!\VC\Auxiliary\Build\vcvars64.bat" >nul || exit /b 1
where cargo >nul 2>^&1 || set "PATH=%USERPROFILE%\.cargo\bin;%PATH%"
cd /d "%~dp0.."
where npm >nul 2>^&1 || (echo npm not found - install Node.js first ^& exit /b 1)
if not exist node_modules (call npm ci || exit /b 1)
npm run tauri -- build --bundles nsis -- --locked
