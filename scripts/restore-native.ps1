#requires -Version 5.1
<#
.SYNOPSIS
    一键紧急安全回滚：把 Intel AX211 蓝牙适配器交还 Windows 原生驱动（ibtusb / BTHUSB）。

.DESCRIPTION
    AirPodsBridge 正常工作时会把蓝牙适配器接管到 WinUSB，再经 usbip-win2 虚拟总线交还系统。
    本脚本用于紧急场景：停止 AirPodsBridgeService，调用服务程序的 --restore-native 让适配器
    回到原生驱动，并用 pnputil 展示本机 Intel AX211 适配器当前驱动状态以确认已安全回归。

    步骤：
      1. 校验管理员权限；
      2. 停止 AirPodsBridgeService（若存在）；
      3. 执行 AirPodsBridge.Service.exe --restore-native；
      4. 如传入 -Uninstall，再执行 --uninstall 彻底卸载服务；
      5. 用 pnputil 枚举 Intel AX211 适配器实例，展示当前驱动并确认已回归原生 ibtusb / BTHUSB。

.PARAMETER Uninstall
    回滚后进一步彻底卸载 AirPodsBridgeService 服务。

.EXAMPLE
    .\scripts\restore-native.ps1

.EXAMPLE
    .\scripts\restore-native.ps1 -Uninstall
#>
[CmdletBinding()]
param(
    [switch]$Uninstall
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$ScriptDir = $PSScriptRoot
$Root      = Split-Path -Parent $ScriptDir
$SvcExe    = Join-Path $Root 'dist\bridge\AirPodsBridge.Service.exe'
$ServiceName = 'AirPodsBridgeService'

function Write-Step([string]$m) { Write-Host "`n==> $m" -ForegroundColor Cyan }
function Write-Warn([string]$m) { Write-Host "[WARN] $m" -ForegroundColor Yellow }
function Fail([string]$m)       { Write-Host "`n[ERROR] $m" -ForegroundColor Red; exit 1 }

function Test-Admin {
    $id = [Security.Principal.WindowsIdentity]::GetCurrent()
    $pr = New-Object Security.Principal.WindowsPrincipal($id)
    return $pr.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Request-Elevation {
    $argList = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', ('"' + $PSCommandPath + '"'))
    if ($Uninstall) { $argList += '-Uninstall' }
    Write-Host '回滚需要管理员权限，正在请求提升……' -ForegroundColor Yellow
    try {
        Start-Process -FilePath (Get-Process -Id $PID).Path -Verb RunAs -ArgumentList $argList
    } catch {
        Fail ("无法提升到管理员权限：" + $_.Exception.Message + "（请右键『以管理员身份运行』）")
    }
    exit 0
}

function Resolve-ServiceExe {
    if (Test-Path -LiteralPath $SvcExe) { return $SvcExe }
    # 回退：从已安装的 Windows 服务读取 binPath
    $svc = Get-CimInstance -ClassName Win32_Service -Filter ("Name='" + $ServiceName + "'") -ErrorAction SilentlyContinue
    if ($svc -and $svc.PathName) {
        $p = $svc.PathName.Trim()
        if ($p.StartsWith('"')) {
            $end = $p.IndexOf('"', 1)
            if ($end -gt 0) { $p = $p.Substring(1, $end - 1) }
        } else {
            $sp = $p.IndexOf(' ')
            if ($sp -gt 0) { $p = $p.Substring(0, $sp) }
        }
        if (Test-Path -LiteralPath $p) { return $p }
    }
    return $null
}

if (-not (Test-Admin)) { Request-Elevation }

# ---------------------------------------------------------------------------
# 1) 停止服务
# ---------------------------------------------------------------------------
Write-Step '停止 AirPodsBridgeService（若存在）'
$svc = Get-Service -Name $ServiceName -ErrorAction SilentlyContinue
if ($null -eq $svc) {
    Write-Host '    服务未安装，跳过停止。' -ForegroundColor Gray
} else {
    if ($svc.Status -ne 'Stopped') {
        try {
            Stop-Service -Name $ServiceName -Force -ErrorAction Stop
            (Get-Service -Name $ServiceName).WaitForStatus('Stopped', [TimeSpan]::FromSeconds(60))
            Write-Host '    服务已停止。' -ForegroundColor Green
        } catch {
            Write-Warn ("Stop-Service 失败：" + $_.Exception.Message + "，尝试 sc.exe stop …")
            & sc.exe stop $ServiceName | Out-Null
            Start-Sleep -Seconds 3
        }
    } else {
        Write-Host '    服务已是停止状态。' -ForegroundColor Gray
    }
}

# ---------------------------------------------------------------------------
# 2) 定位并调用 --restore-native
# ---------------------------------------------------------------------------
Write-Step '交还适配器到原生驱动：--restore-native'
$exe = Resolve-ServiceExe
if ($null -eq $exe) {
    Fail "未找到 AirPodsBridge.Service.exe（既不在 dist\bridge\，也不在已安装服务路径中）。`n请先运行 scripts\build.ps1。"
}
Write-Host "    使用：$exe" -ForegroundColor Gray
& $exe --restore-native
$rc = $LASTEXITCODE
if ($rc -ne 0) {
    Write-Warn "(--restore-native) 返回非零退出码 $rc；请查看上方输出与下方 pnputil 结果。"
} else {
    Write-Host '    --restore-native 执行成功。' -ForegroundColor Green
}

# ---------------------------------------------------------------------------
# 3) 可选：彻底卸载服务
# ---------------------------------------------------------------------------
if ($Uninstall) {
    Write-Step '彻底卸载服务：--uninstall'
    & $exe --uninstall
    $rc2 = $LASTEXITCODE
    if ($rc2 -ne 0) {
        Write-Warn "(--uninstall) 返回非零退出码 $rc2。"
    } else {
        Write-Host '    服务已卸载。' -ForegroundColor Green
    }
}

# ---------------------------------------------------------------------------
# 4) 展示 Intel AX211 当前驱动状态
# ---------------------------------------------------------------------------
Write-Step '检查 Intel AX211 蓝牙适配器当前驱动状态 (pnputil)'
$pnpOut = ''
try {
    $allBt = (& pnputil.exe /enum-devices /class Bluetooth /properties 2>&1 | Out-String)
    $blocks = $allBt -split "(?m)(?=^Instance ID:)"
    $ax211 = $blocks | Where-Object { $_ -match 'VID_8087&PID_0033' }
    if ($ax211) {
        $pnpOut = ($ax211 -join "`n")
    } else {
        $pnpOut = (& pnputil.exe /enum-devices /class Bluetooth 2>&1 | Out-String)
    }
} catch {
    Write-Warn ("pnputil 调用失败：" + $_.Exception.Message)
}
Write-Host $pnpOut

if ($pnpOut -match 'ibtusb|BTHUSB') {
    Write-Host '[OK] 检测到原生驱动标识（ibtusb / BTHUSB），适配器已安全回归 Windows 原生蓝牙栈。' -ForegroundColor Green
} else {
    Write-Warn '未在 pnputil 输出中匹配到 ibtusb/BTHUSB。若适配器仍被占用，请重启电脑后再次确认，必要时在设备管理器中检查。'
}

Write-Host "`n[完成] 安全回滚流程结束。" -ForegroundColor Green
if ($Uninstall) {
    Write-Host '（已按 -Uninstall 卸载 AirPodsBridgeService。）' -ForegroundColor Gray
}
Write-Host '建议重启电脑，让蓝牙栈完全恢复到原生状态。' -ForegroundColor Gray
exit 0
