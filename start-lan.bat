@echo off
setlocal
title sqad
cd /d "%~dp0"
set "PROJ=%~1"
if not defined PROJ set /p "PROJ=Project directory: "
if not defined PROJ exit /b 2
echo Trusted networks only. HTTP is not encrypted.
set "SQAD_PIN="
set /p "SQAD_PIN=Choose a PIN (6-12 digits) for this session: "
"%~dp0sqad.exe" --project "%PROJ%" --port 4748 --lan --open
set "SQAD_PIN="
pause
