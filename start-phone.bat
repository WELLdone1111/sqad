@echo off
setlocal
title SQAD - Tailscale
if "%~1"=="" (
  "%~dp0sqad.exe" --project "%~dp0." --phone --open
) else (
  "%~dp0sqad.exe" --project "%~1" --phone --open
)
if errorlevel 1 pause
