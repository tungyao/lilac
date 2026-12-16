@echo off
rem Thin cmd.exe wrapper around scripts\build-windows.ps1
rem Usage: scripts\build-windows.cmd [-DebugBuild] [-SkipTests] [-NoZip] [-Locked]
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0build-windows.ps1" %*
exit /b %ERRORLEVEL%
