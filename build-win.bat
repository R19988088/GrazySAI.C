@echo off
call "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat"
cd /d "E:\000 app\GrazySAI\GrazySAI-src"
set "RUSTC=%USERPROFILE%\.cargo\bin\rustc.exe"
"%USERPROFILE%\.cargo\bin\cargo.exe" build --release --target x86_64-pc-windows-msvc -p paint-app > build-win.log 2>&1
copy /Y "target\x86_64-pc-windows-msvc\release\GrazySAI.exe" "target\release\GrazySAI.exe" >nul
echo EXITCODE=%ERRORLEVEL% >> build-win.log
