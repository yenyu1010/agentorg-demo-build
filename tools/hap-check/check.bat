@echo off
chcp 65001 >nul
if "%~1"=="" (
  echo Drag the folder with the 8 videos onto this file.
  pause
  exit /b 1
)
python "%~dp0hap_check.py" %*
pause
