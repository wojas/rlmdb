@echo off
rem Toolchain setup for scripts/windows-test.sh. Copy this file to the work
rem directory on the Windows machine as env.cmd, or name it with
rem WINDOWS_ENV. It is `call`ed from that directory before every command.
rem It keeps everything under the directory it lives in:
rem
rem   rustup\  cargo\   rustup-init.exe, run with RUSTUP_HOME and CARGO_HOME
rem                     set as below, with the stable toolchain for the host
rem                     (x86_64-pc-windows-msvc) and
rem                     `rustup toolchain install stable-x86_64-pc-windows-gnu`
rem                     for the MinGW build
rem   msys64\           MSYS2, with `pacman -S mingw-w64-x86_64-gcc` for the
rem                     C reference library and the GNU target
rem   target\           the build directory of cargo and the scratch of the
rem                     tests (CARGO_TARGET_TMPDIR). Test environments
rem                     there are full map-size files on Windows. So delete
rem                     it between sessions, or point CARGO_TARGET_DIR,
rem                     TEMP and TMP at a drive with room. The temporary
rem                     directories of the tests follow TEMP.
rem   src\              the checkout, sent by windows-test.sh
rem
rem MSVC needs the Visual Studio Build Tools (C++ workload) on the machine.
rem Their vcvars64.bat can be `call`ed here too.
set RUSTUP_HOME=%~dp0rustup
set CARGO_HOME=%~dp0cargo
set CARGO_TARGET_DIR=%~dp0target
set PATH=%~dp0cargo\bin;%~dp0msys64\mingw64\bin;%PATH%
