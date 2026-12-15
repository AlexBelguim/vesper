@echo off
rem Starts Vesper with its own tabs and settings (profile "test"), apart from the real session.
set VESPER_PROFILE=test
start "" "%LOCALAPPDATA%\Vesper\vesper.exe"

