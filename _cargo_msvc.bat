@echo off
call "C:\Program Files\Microsoft Visual Studio\2022\Community\Common7\Tools\VsDevCmd.bat" -arch=amd64 >nul 2>&1
cd /d D:\code\rust\adk-agent
rem W-NEW-10 batch: system proxy 127.0.0.1:7897 process is dead; NO_PROXY bypass for crates.io hosts
set NO_PROXY=index.crates.io,static.crates.io,crates.io
set no_proxy=index.crates.io,static.crates.io,crates.io
%* 2>&1
