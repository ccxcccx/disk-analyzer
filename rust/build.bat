@echo off
rem Build script: compiles the Windows compat shim then runs cargo.
rem Usage: build.bat [debug]
rem Output: target\release\disk-analyzer-gui.exe

setlocal
cd /d "%~dp0"

set RUSTUP_HOME=D:\dev\rust\rustup
set CARGO_HOME=D:\dev\rust\cargo
set PATH=%RUSTUP_HOME%\toolchains\stable-x86_64-pc-windows-gnu\bin;%CARGO_HOME%\bin;%PATH%

set GCC=D:\server\mingw64\bin\gcc.exe
if not exist "%GCC%" set GCC=gcc.exe

if not exist "compat\woa_shim.o" (
    echo Building compat shim...
    "%GCC%" -c -O2 -o compat\woa_shim.o compat\woa_shim.c || exit /b 1
)

rem Old Windows builds lack WaitOnAddress in kernel32; forward to kernelbase.
set RUSTFLAGS=-C link-arg=-Wl,--wrap=WaitOnAddress -C link-arg=-Wl,--wrap=WakeByAddressSingle -C link-arg=-Wl,--wrap=WakeByAddressAll -C link-arg=%CD%\compat\woa_shim.o

if /i "%1"=="debug" (
    cargo build
) else (
    cargo build --release
)
