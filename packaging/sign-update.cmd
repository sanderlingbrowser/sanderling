@echo off
rem Signs the announcement of an update, on the computer that has the keys. For the person who
rem releases: fill in the two lines below, put this next to update.key and sanderling-release.exe,
rem and double-click it once the release is on GitHub. It shows no key and no password.
rem See updater/README.md.
setlocal
set VERSION=0.1.0-preview.1
rem From SHA256SUMS.txt of the build, not from the release page.
set SHA256=FILL_IN

set NAME=sanderling-%VERSION%-windows-x64.tar.zst
set PLACE=https://github.com/sanderlingbrowser/sanderling/releases/download/v%VERSION%
set KEYS=%~dp0
set WORK=%~dp0signed-%VERSION%
if not exist "%WORK%" mkdir "%WORK%"
cd /d "%WORK%" || goto failed

echo Getting the published update...
"%SystemRoot%\System32\curl.exe" -fL --retry 3 -o "%NAME%" "%PLACE%/%NAME%" || goto failed
"%SystemRoot%\System32\certutil.exe" -hashfile "%NAME%" SHA256 | "%SystemRoot%\System32\findstr.exe" /i /x "%SHA256%" >nul || goto changed
"%KEYS%sanderling-release.exe" announce %VERSION% %VERSION% %PLACE% "%NAME%" || goto failed
"%KEYS%sanderling-release.exe" sign "%KEYS%update.key" announcement.json || goto failed

echo.
echo DONE. The signed file is
echo   %WORK%\preview.txt
echo It is public and holds no secret, so it can be sent to anyone.
if not defined UNATTENDED pause
exit /b 0

:changed
echo.
echo STOPPED: the published file is not the one that was built. Nothing was signed.
if not defined UNATTENDED pause
exit /b 1

:failed
echo.
echo STOPPED: that did not work, see above. Nothing was published.
if not defined UNATTENDED pause
exit /b 1
