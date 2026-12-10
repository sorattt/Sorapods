#requires -Version 5.1
<#
.SYNOPSIS
    安装 usbip-win2 v0.9.8.1（微软签名）——AirPodsBridge 的虚拟 USB 总线。

.DESCRIPTION
    AirPodsBridge 不安装任何自研内核驱动，而是把系统蓝牙适配器接管到 Windows 内置的 WinUSB，
    再用微软签名的 usbip-win2 作为「虚拟 USB 主机控制器」把适配器交还给 Windows 蓝牙栈。
    因此本脚本下载并安装官方 usbip-win2 v0.9.8.1。

    流程：
      1. 若 %ProgramFiles%\USBip\usbip.exe 已存在，则提示并跳过（-Force 可强制重下）。
      2. 下载官方安装器到 deps\USBip-0.9.8.1-x64.exe。
      3. 强制校验 SHA-256，不匹配则删除并报错退出。
      4. 默认以管理员权限运行安装器；安装后提示重启电脑以初始化虚拟总线。

.PARAMETER Force
    即使已安装或本地已有安装包，也强制重新下载并校验。

.PARAMETER DownloadOnly
    仅下载并校验 SHA-256，不运行安装器（无需管理员权限）。

.EXAMPLE
    .\scripts\install-usbip.ps1

.EXAMPLE
    .\scripts\install-usbip.ps1 -DownloadOnly
#>
[CmdletBinding()]
param(
    [switch]$Force,
    [switch]$DownloadOnly
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$ScriptDir      = $PSScriptRoot
$Root           = Split-Path -Parent $ScriptDir
$DepsDir        = Join-Path $Root 'deps'
$Installer      = Join-Path $DepsDir 'USBip-0.9.8.1-x64.exe'
$Url            = 'https://github.com/vadimgrn/usbip-win2/releases/download/v.0.9.8.1/USBip-0.9.8.1-x64.exe'
$ExpectedSha256 = '38CAD6D4432B52D5BB9409D9AD03B72FDFFC4ADA4CD3A48FBECA1A2752A8518A'
$UsbipExe       = Join-Path $env:ProgramFiles 'USBip\usbip.exe'

function Write-Step([string]$m) { Write-Host "`n==> $m" -ForegroundColor Cyan }
function Fail([string]$m)       { Write-Host "`n[ERROR] $m" -ForegroundColor Red; exit 1 }

function Test-Admin {
    $id = [Security.Principal.WindowsIdentity]::GetCurrent()
    $pr = New-Object Security.Principal.WindowsPrincipal($id)
    return $pr.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Request-Elevation {
    $argList = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', ('"' + $PSCommandPath + '"'))
    if ($Force)        { $argList += '-Force' }
    if ($DownloadOnly) { $argList += '-DownloadOnly' }
    Write-Host '需要管理员权限，正在请求提升……' -ForegroundColor Yellow
    try {
        Start-Process -FilePath (Get-Process -Id $PID).Path -Verb RunAs -ArgumentList $argList
    } catch {
        Fail ("无法提升到管理员权限：" + $_.Exception.Message + "（请右键『以管理员身份运行』）")
    }
    exit 0
}

function Get-Sha256([string]$path) {
    return (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToUpperInvariant()
}

# ---------------------------------------------------------------------------
# 已安装 / 权限检查
# ---------------------------------------------------------------------------
if (-not $DownloadOnly) {
    if ((Test-Path -LiteralPath $UsbipExe) -and (-not $Force)) {
        Write-Host "[跳过] 已检测到 usbip-win2：$UsbipExe" -ForegroundColor Green
        Write-Host "        如需强制重新下载/安装，请加 -Force。" -ForegroundColor Gray
        exit 0
    }
    if (-not (Test-Admin)) { Request-Elevation }
} else {
    Write-Host '[-DownloadOnly] 仅下载并校验 SHA-256，不运行安装器。' -ForegroundColor Gray
}

# ---------------------------------------------------------------------------
# 下载 + 强制校验
# ---------------------------------------------------------------------------
New-Item -ItemType Directory -Force -Path $DepsDir | Out-Null
try { [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12 } catch { }

$needDownload = $true
if ((Test-Path -LiteralPath $Installer) -and (-not $Force)) {
    Write-Step '发现本地安装包，校验 SHA-256'
    $existing = Get-Sha256 $Installer
    if ($existing -eq $ExpectedSha256) {
        Write-Host "    校验通过：$existing" -ForegroundColor Green
        $needDownload = $false
    } else {
        Write-Host "    已存在文件校验失败（$existing），将重新下载。" -ForegroundColor Yellow
        Remove-Item -LiteralPath $Installer -Force
    }
}

if ($needDownload) {
    Write-Step '下载 usbip-win2 v0.9.8.1'
    Write-Host "    $Url"
    try {
        Invoke-WebRequest -Uri $Url -OutFile $Installer -UseBasicParsing
    } catch {
        Fail ("下载失败：" + $_.Exception.Message)
    }
    if (-not (Test-Path -LiteralPath $Installer)) { Fail '下载后未找到安装包文件。' }
}

Write-Step '强制校验 SHA-256'
$actual = Get-Sha256 $Installer
Write-Host "    期望：$ExpectedSha256"
Write-Host "    实际：$actual"
if ($actual -ne $ExpectedSha256) {
    Remove-Item -LiteralPath $Installer -Force -ErrorAction SilentlyContinue
    Fail 'SHA-256 校验失败，已删除不匹配的安装包。'
}
Write-Host '    校验通过 ✔' -ForegroundColor Green

if ($DownloadOnly) {
    Write-Step '完成（-DownloadOnly）：安装包已下载并通过校验'
    Write-Host "    $Installer" -ForegroundColor Green
    exit 0
}

# ---------------------------------------------------------------------------
# 运行安装器（管理员）
# ---------------------------------------------------------------------------
Write-Step '以管理员权限运行 usbip-win2 安装器'
try {
    $proc = Start-Process -FilePath $Installer -Verb RunAs -Wait -PassThru
    if ($proc.ExitCode -ne 0) {
        Fail "安装器返回非零退出码 $($proc.ExitCode)。"
    }
} catch {
    Fail ("运行安装器失败：" + $_.Exception.Message)
}

Write-Host "`n[完成] usbip-win2 v0.9.8.1 已安装。" -ForegroundColor Green
Write-Host '请【重启电脑】以完成 usbip-win2 虚拟总线（虚拟蓝牙适配器）初始化；' -ForegroundColor Yellow
Write-Host '重启后再运行 scripts\install-service.ps1 安装 AirPodsBridge 服务。' -ForegroundColor Yellow
exit 0
