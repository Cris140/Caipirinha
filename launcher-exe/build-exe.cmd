@echo off
rem Recompila o Launcher.exe (procura o launcher.ps1 ao lado dele ou na pasta Caipirinha)
cd /d "%~dp0"
set ICON=
if exist launcher.ico set ICON=/win32icon:launcher.ico
"%SystemRoot%\Microsoft.NET\Framework64\v4.0.30319\csc.exe" /nologo /target:winexe /optimize+ %ICON% /out:..\Launcher.exe /reference:System.Windows.Forms.dll Launcher.cs
echo exit %errorlevel%
