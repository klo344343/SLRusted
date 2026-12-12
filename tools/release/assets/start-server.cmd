@echo off
setlocal
pushd "%~dp0" || exit /b 1
slrusted.exe --offline --bind 127.0.0.1 --config slrusted.toml -appdatapath AppData %*
set "SLRUSTED_STATUS=%ERRORLEVEL%"
popd
exit /b %SLRUSTED_STATUS%
