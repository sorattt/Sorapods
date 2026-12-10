#requires -Version 5.1
<#
.SYNOPSIS
    安装并（可选）启动 AirPodsBridge Windows 服务。

.DESCRIPTION
    前置条件：
      1. 已运行 scripts\build.ps1，存在 dist\bridge\AirPodsBridge.Service.exe；
      2. 已运行 scripts\install-usbip.ps1 并重启，存在 %ProgramFiles%\USBip\usbip.exe。
    随后调用 dist\bridge\AirPodsBridge.Service.exe --install 注册 LocalSystem 服务，
    并输出 --status 状态。

.PARAMETER NoStart
    安装后不立即启动服务（向服务程序透传 --no-start）。

.EXAMPLE
    .\scripts\install-service.ps1

.EXAMPLE
    .\scripts\install-service.ps1 -NoStart
#>
[CmdletBinding()]
param(
    [switch]$NoStart
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$ScriptDir = $PSScriptRoot
$Root      = Split-Path -Parent $ScriptDir
$SvcExe    = Join-Path $Root 'dist\bridge\AirPodsBridge.Service.exe'
$UsbipExe  = Join-Path $env:ProgramFiles 'USBip\usbip.exe'

function Write-Step([string]$m) { Write-Host "`n==> $m" -ForegroundColor Cyan }
function Fail([string]$m)       { Write-Host "`n[ERROR] $m" -ForegroundColor Red; exit 1 }

function Test-Admin {
    $id = [Security.Principal.WindowsIdentity]::GetCurrent()
    $pr = New-Object Security.Principal.WindowsPrincipal($id)
    return $pr.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Request-Elevation {
    $argList = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', ('"' + $PSCommandPath + '"'))
    if ($NoStart) { $argList += '-NoStart' }
    Write-Host '需要管理员权限，正在请求提升……' -ForegroundColor Yellow
    try {
        Start-Process -FilePath (Get-Process -Id $PID).Path -Verb RunAs -ArgumentList $argList
    } catch {
        Fail ("无法提升到管理员权限：" + $_.Exception.Message + "（请右键『以管理员身份运行』）")
    }
    exit 0
}

if (-not (Test-Admin)) { Request-Elevation }

# ---------------------------------------------------------------------------
# 前置校验
# ---------------------------------------------------------------------------
if (-not (Test-Path -LiteralPath $SvcExe)) {
    Fail "未找到服务可执行文件：$SvcExe`n请先运行 scripts\build.ps1 完成构建。"
}
if (-not (Test-Path -LiteralPath $UsbipExe)) {
    Fail "未检测到 usbip-win2：$UsbipExe`n请先运行 scripts\install-usbip.ps1 安装并重启电脑。"
}
Write-Host "[OK] 服务程序：$SvcExe" -ForegroundColor Green
Write-Host "[OK] usbip-win2：$UsbipExe" -ForegroundColor Green

# ---------------------------------------------------------------------------
# 安装
# ---------------------------------------------------------------------------
$installArgs = @('--install')
if ($NoStart) { $installArgs += '--no-start' }

Write-Step ("安装服务：" + $SvcExe + ' ' + ($installArgs -join ' '))
& $SvcExe @installArgs
$rc = $LASTEXITCODE
if ($rc -ne 0) { Fail "服务安装失败，退出码 $rc。" }

# ---------------------------------------------------------------------------
# 状态
# ---------------------------------------------------------------------------
Write-Step '服务状态 (--status)'
& $SvcExe --status

Write-Host "`n[完成] AirPodsBridgeService 已安装" -ForegroundColor Green
if ($NoStart) {
    Write-Host '（已使用 -NoStart，服务未启动；可在需要时手动启动。）' -ForegroundColor Gray
}
Write-Host '如仍未启动音频显示，请运行 scripts\start-app.ps1 打开前端。' -ForegroundColor Gray
exit 0
