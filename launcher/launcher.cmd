@echo off
setlocal
powershell.exe -NoProfile -ExecutionPolicy Bypass -STA -File "%~dp0bin\launcher2.ps1" %*
exit /b %errorlevel%
