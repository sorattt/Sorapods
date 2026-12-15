#requires -Version 5.1
<#
.SYNOPSIS
    启动 Sorapods.WinUI 前端（托盘 + 主窗）。

.DESCRIPTION
    启动 dist\app\sorapods-winui.exe。若该文件不存在，则提示先运行 scripts\build.ps1。
    该前端会自动通过命名管道连接（并在需要时拉起）sorapodsd.exe。

.EXAMPLE
    .\scripts\start-app.ps1
#>
[CmdletBinding()]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$ScriptDir = $PSScriptRoot
$Root      = Split-Path -Parent $ScriptDir
$AppExe    = Join-Path $Root 'dist\app\sorapods-winui.exe'

if (-not (Test-Path -LiteralPath $AppExe)) {
    Write-Host "[ERROR] 未找到前端可执行文件：$AppExe" -ForegroundColor Red
    Write-Host '        请先运行 scripts\build.ps1 完成构建。' -ForegroundColor Yellow
    exit 1
}

Write-Host "==> 启动 Sorapods.WinUI：$AppExe" -ForegroundColor Cyan
try {
    Start-Process -FilePath $AppExe -WorkingDirectory (Split-Path -Parent $AppExe)
} catch {
    Write-Host ("[ERROR] 启动失败：" + $_.Exception.Message) -ForegroundColor Red
    exit 1
}
Write-Host '[OK] 已发起启动；程序将常驻系统托盘。' -ForegroundColor Green
exit 0
