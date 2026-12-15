@echo off
rem 构建脚本：编译 Windows 兼容补丁并调用 cargo。
rem 用法：build.bat [debug]
rem 产物：target\release\disk-analyzer-gui.exe

setlocal
cd /d "%~dp0"

set RUSTUP_HOME=D:\dev\rust\rustup
set CARGO_HOME=D:\dev\rust\cargo
set PATH=%RUSTUP_HOME%\toolchains\stable-x86_64-pc-windows-gnu\bin;%CARGO_HOME%\bin;%PATH%

set GCC=D:\server\mingw64\bin\gcc.exe
if not exist "%GCC%" (
    echo 找不到 gcc：%GCC%
    echo 请修改 build.bat 里的 GCC 路径，或把 MinGW 的 bin 加入 PATH。
    exit /b 1
)

if not exist "compat\woa_shim.o" (
    echo 编译兼容补丁...
    "%GCC%" -c -O2 -o compat\woa_shim.o compat\woa_shim.c || exit /b 1
)

rem 老系统 kernel32 缺少 WaitOnAddress 系列符号，用 --wrap 转发到 kernelbase。
set RUSTFLAGS=-C link-arg=-Wl,--wrap=WaitOnAddress -C link-arg=-Wl,--wrap=WakeByAddressSingle -C link-arg=-Wl,--wrap=WakeByAddressAll -C link-arg=%CD%\compat\woa_shim.o

if /i "%1"=="debug" (
    cargo build
) else (
    cargo build --release
)
