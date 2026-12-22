@echo off
REM NOTE: Originally written for a Windows dev environment. On macOS/Linux, feel free to port this pipeline to shell scripts or delete db\ and root db.ps1/db.cmd — the Rust shell does not depend on them.
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0db.ps1" %*
exit /b %ERRORLEVEL%
