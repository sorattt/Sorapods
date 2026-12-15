#requires -Version 5.1
<#
.SYNOPSIS
    为 Sorapods 创建快捷方式与开机自启配置（无需管理员权限）。

.DESCRIPTION
    可选开关（可同时使用）：
        -StartMenu        在开始菜单创建 Sorapods.lnk（指向根目录 Sorapods.exe，图标取 dist\app\Assets\app.ico）。
        -Desktop          在当前用户桌面创建 Sorapods.lnk（仅在显式传 -Desktop 时创建）。
        -Autostart        写入 HKCU Run 项：Sorapods = "<Root>\Sorapods.exe" --tray（并清理旧的 "Sorapods Daemon" 项，避免双起）。
        -RemoveAutostart  移除上述 HKCU Run 自启项。

    不带任何开关时，仅打印中文用法说明，不修改桌面或注册表。

.EXAMPLE
    .\scripts\install-shortcut.ps1 -StartMenu
    .\scripts\install-shortcut.ps1 -StartMenu -Desktop -Autostart

.EXAMPLE
    .\scripts\install-shortcut.ps1 -RemoveAutostart
#>
[CmdletBinding()]
param(
    [switch]$StartMenu,
    [switch]$Desktop,
    [switch]$Autostart,
    [switch]$RemoveAutostart
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$ScriptDir = $PSScriptRoot
$Root      = Split-Path -Parent $ScriptDir
$AppExe    = Join-Path $Root 'Sorapods.exe'
$Icon      = Join-Path $Root 'dist\app\Assets\app.ico'
$RunKey    = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$RunValue  = 'Sorapods'
$OldRunValue = 'Sorapods Daemon'

function Write-Info([string]$msg) { Write-Host $msg -ForegroundColor Cyan }
function Write-Ok([string]$msg)   { Write-Host "[OK] $msg" -ForegroundColor Green }
function Write-Warn([string]$msg) { Write-Host "[!] $msg" -ForegroundColor Yellow }

function Show-Usage {
    Write-Host ''
    Write-Host 'Sorapods 快捷方式 / 自启配置工具（无需管理员权限）' -ForegroundColor Cyan
    Write-Host ''
    Write-Host '用法：'
    Write-Host '  .\scripts\install-shortcut.ps1 -StartMenu        在开始菜单创建快捷方式'
    Write-Host '  .\scripts\install-shortcut.ps1 -Desktop          在当前用户桌面创建快捷方式'
    Write-Host '  .\scripts\install-shortcut.ps1 -Autostart        设置开机自启（托盘常驻）'
    Write-Host '  .\scripts\install-shortcut.ps1 -RemoveAutostart  取消开机自启'
    Write-Host ''
    Write-Host '可组合使用，例如：'
    Write-Host '  .\scripts\install-shortcut.ps1 -StartMenu -Desktop -Autostart'
    Write-Host ''
    Write-Host '说明：不带任何开关时不会修改桌面或注册表。' -ForegroundColor Yellow
    Write-Host ''
}

function New-Shortcut([string]$linkPath) {
    $shell = New-Object -ComObject WScript.Shell
    try {
        $sc = $shell.CreateShortcut($linkPath)
        $sc.TargetPath       = $AppExe
        $sc.WorkingDirectory = $Root
        $sc.Description      = 'Sorapods'
        if (Test-Path -LiteralPath $Icon) {
            $sc.IconLocation = "$Icon,0"
        }
        else {
            $sc.IconLocation = "$AppExe,0"
        }
        $sc.Save()
    }
    finally {
        [void][System.Runtime.InteropServices.Marshal]::ReleaseComObject($shell)
    }
}

# ---------------------------------------------------------------------------
# 无参数：仅打印用法，不做任何修改
# ---------------------------------------------------------------------------
if (-not ($StartMenu -or $Desktop -or $Autostart -or $RemoveAutostart)) {
    Show-Usage
    exit 0
}

# 需要创建快捷方式 / 自启时才校验主程序是否存在
if (($StartMenu -or $Desktop -or $Autostart) -and -not (Test-Path -LiteralPath $AppExe)) {
    Write-Host "[ERROR] 未找到 Sorapods.exe：$AppExe" -ForegroundColor Red
    Write-Host '        请先运行 scripts\build.ps1 生成根目录的 Sorapods.exe。' -ForegroundColor Yellow
    exit 1
}

# ---------------------------------------------------------------------------
# 开始菜单快捷方式
# ---------------------------------------------------------------------------
if ($StartMenu) {
    $programs = [Environment]::GetFolderPath('Programs')
    $lnk = Join-Path $programs 'Sorapods.lnk'
    New-Shortcut $lnk
    Write-Ok "已创建开始菜单快捷方式：$lnk"
}

# ---------------------------------------------------------------------------
# 桌面快捷方式（仅显式 -Desktop 时）
# ---------------------------------------------------------------------------
if ($Desktop) {
    $desktopDir = [Environment]::GetFolderPath('Desktop')
    $lnk = Join-Path $desktopDir 'Sorapods.lnk'
    New-Shortcut $lnk
    Write-Ok "已创建桌面快捷方式：$lnk"
}

# ---------------------------------------------------------------------------
# 开机自启（HKCU Run）
# ---------------------------------------------------------------------------
if ($RemoveAutostart) {
    if (-not (Test-Path $RunKey)) {
        New-Item -Path $RunKey -Force | Out-Null
    }
    Remove-ItemProperty -Path $RunKey -Name $RunValue -ErrorAction SilentlyContinue
    Remove-ItemProperty -Path $RunKey -Name $OldRunValue -ErrorAction SilentlyContinue
    Write-Ok '已移除开机自启项（Sorapods / Sorapods Daemon）。'
}
elseif ($Autostart) {
    if (-not (Test-Path $RunKey)) {
        New-Item -Path $RunKey -Force | Out-Null
    }
    # 清理旧的守护进程自启项，避免与托盘启动叠加（双起）。
    Remove-ItemProperty -Path $RunKey -Name $OldRunValue -ErrorAction SilentlyContinue
    $value = '"' + $AppExe + '" --tray'
    Set-ItemProperty -Path $RunKey -Name $RunValue -Value $value
    Write-Ok "已设置开机自启：$RunValue = $value"
}

exit 0
