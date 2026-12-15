#requires -Version 5.1
<#
.SYNOPSIS
    Sorapods 一键构建脚本：AirPodsBridge.Service (C#) + sorapodsd (Rust) + Sorapods.WinUI (WinUI 3) + Sorapods 启动器。

.DESCRIPTION
    依次构建四层产物并汇总到仓库根目录的 dist/ 下（启动器落在仓库根目录）：
        dist/bridge/AirPodsBridge.Service.exe   —— LocalSystem 后台服务（WinUSB + usbip-win2）
        dist/app/sorapodsd.exe                     —— Rust 守护进程（AAP 会话 / 麦克风管线）
        dist/app/sorapods-winui.exe                —— WinUI 3 前端（托盘 + 主窗，sorapodsd 的 IPC 客户端）
        Sorapods.exe                               —— 仓库根目录原生无黑框启动器（双击即启动，单文件）

    构建顺序：Bridge 服务 → sorapodsd → WinUI → 启动器；四者都要成功。
    任一步骤失败立即中止并返回非零退出码。

.PARAMETER Clean
    构建前清理 dist/ 以及各工程的中间产物（bin/obj/target），保证从零重新编译。

.EXAMPLE
    .\scripts\build.ps1

.EXAMPLE
    .\scripts\build.ps1 -Clean
#>
[CmdletBinding()]
param(
    [switch]$Clean
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$ScriptDir  = $PSScriptRoot
$Root       = Split-Path -Parent $ScriptDir
$Dist       = Join-Path $Root 'dist'
$DistBridge = Join-Path $Dist 'bridge'
$DistApp    = Join-Path $Dist 'app'
$BridgeProj = Join-Path $Root 'src\bridge\AirPodsBridge.Service.csproj'
$DaemonDir  = Join-Path $Root 'src\daemon'
$WinUIProj  = Join-Path $Root 'src\winui\Sorapods.WinUI\Sorapods.WinUI.csproj'
$LauncherProj     = Join-Path $Root 'src\launcher\Sorapods.Launcher.csproj'
$RootLauncherExe  = Join-Path $Root 'Sorapods.exe'

function Write-Step([string]$msg) { Write-Host "`n==> $msg" -ForegroundColor Cyan }
function Write-Ok([string]$msg)   { Write-Host "    [OK] $msg" -ForegroundColor Green }
function Fail([string]$msg)       { Write-Host "`n[ERROR] $msg" -ForegroundColor Red; exit 1 }

function Assert-Tool([string]$name, [string]$hint) {
    if (-not (Get-Command $name -ErrorAction SilentlyContinue)) {
        Fail "找不到命令 '$name'。$hint"
    }
}

function Get-SizeText([string]$path) {
    $len = (Get-Item -LiteralPath $path).Length
    if ($len -ge 1MB) { return ('{0:N2} MB' -f ($len / 1MB)) }
    if ($len -ge 1KB) { return ('{0:N1} KB' -f ($len / 1KB)) }
    return ("$len B")
}

function Show-Artifact([string]$path, [string]$label) {
    if (-not (Test-Path -LiteralPath $path)) { Fail "预期产物不存在：$path" }
    $item = Get-Item -LiteralPath $path
    Write-Ok ("{0}: {1}  ({2})" -f $label, $item.FullName, (Get-SizeText $path))
}

# ---------------------------------------------------------------------------
# 前置检查
# ---------------------------------------------------------------------------
Assert-Tool 'dotnet' '请安装 .NET 10 SDK：https://dotnet.microsoft.com/download'
Assert-Tool 'cargo'  '请安装 Rust 工具链：https://rustup.rs/（目标 x86_64-pc-windows-msvc）'

foreach ($p in @($BridgeProj, $WinUIProj, $LauncherProj, (Join-Path $DaemonDir 'Cargo.toml'))) {
    if (-not (Test-Path -LiteralPath $p)) { Fail "缺少工程文件：$p（请在仓库根目录运行本脚本）" }
}

# ---------------------------------------------------------------------------
# 清理（可选）
# ---------------------------------------------------------------------------
if ($Clean) {
    Write-Step '清理旧的构建产物 (-Clean)'
    $cleanTargets = @(
        $Dist,
        (Join-Path $Root 'src\bridge\bin'),
        (Join-Path $Root 'src\bridge\obj'),
        (Join-Path $Root 'src\winui\Sorapods.WinUI\bin'),
        (Join-Path $Root 'src\winui\Sorapods.WinUI\obj'),
        (Join-Path $Root 'src\launcher\bin'),
        (Join-Path $Root 'src\launcher\obj'),
        (Join-Path $DaemonDir 'target')
    )
    foreach ($dir in $cleanTargets) {
        if (Test-Path -LiteralPath $dir) {
            Remove-Item -LiteralPath $dir -Recurse -Force
            Write-Host "    已删除 $dir"
        }
    }
    Write-Ok '清理完成'
}

New-Item -ItemType Directory -Force -Path $DistBridge, $DistApp | Out-Null

$started = Get-Date
try {
    # -----------------------------------------------------------------------
    # 1) AirPodsBridge.Service (.NET)  ->  dist/bridge/
    # -----------------------------------------------------------------------
    Write-Step '构建 1/4：AirPodsBridge.Service (.NET, win-x64, self-contained)'
    & dotnet publish $BridgeProj -c Release -r win-x64 --self-contained true -o $DistBridge
    if ($LASTEXITCODE -ne 0) { Fail "dotnet publish (bridge) 失败，退出码 $LASTEXITCODE。" }
    Show-Artifact (Join-Path $DistBridge 'AirPodsBridge.Service.exe') 'AirPodsBridge.Service.exe'

    # -----------------------------------------------------------------------
    # 2) sorapodsd (Rust)  ->  dist/app/sorapodsd.exe
    # -----------------------------------------------------------------------
    Write-Step '构建 2/4：sorapodsd (Rust daemon) — cargo test + cargo build --release'
    Push-Location $DaemonDir
    try {
        & cargo test
        if ($LASTEXITCODE -ne 0) { Fail "cargo test 失败，退出码 $LASTEXITCODE。" }
        & cargo build --release
        if ($LASTEXITCODE -ne 0) { Fail "cargo build --release 失败，退出码 $LASTEXITCODE。" }
    } finally {
        Pop-Location
    }
    $daemonExe = Join-Path $DaemonDir 'target\release\sorapodsd.exe'
    if (-not (Test-Path -LiteralPath $daemonExe)) { Fail "未找到 Rust 产物：$daemonExe" }
    Copy-Item -LiteralPath $daemonExe -Destination (Join-Path $DistApp 'sorapodsd.exe') -Force
    Show-Artifact (Join-Path $DistApp 'sorapodsd.exe') 'sorapodsd.exe'

    # -----------------------------------------------------------------------
    # 3) Sorapods.WinUI (WinUI 3)  ->  dist/app/（与 sorapodsd.exe 同目录）
    # -----------------------------------------------------------------------
    Write-Step '构建 3/4：Sorapods.WinUI (WinUI 3, x64)'
    & dotnet publish $WinUIProj -c Release -p:Platform=x64 -r win-x64 -o $DistApp
    if ($LASTEXITCODE -ne 0) { Fail "dotnet publish (WinUI) 失败，退出码 $LASTEXITCODE。" }

    $winuiExe = Join-Path $DistApp 'sorapods-winui.exe'
    Show-Artifact $winuiExe 'sorapods-winui.exe'
    Show-Artifact (Join-Path $DistApp 'sorapodsd.exe') 'sorapodsd.exe (并排校验)'

    # 关键约束：两个 exe 必须落在同一目录（托盘按文件名拉起 sorapodsd）
    $winuiDir   = Split-Path -Parent $winuiExe
    $daemonInApp = Join-Path $winuiDir 'sorapodsd.exe'
    if (-not (Test-Path -LiteralPath $daemonInApp)) {
        Fail "sorapodsd.exe 与 sorapods-winui.exe 不在同一目录：$winuiDir"
    }
    Write-Ok 'sorapodsd.exe 与 sorapods-winui.exe 位于同一目录'

    # -----------------------------------------------------------------------
    # 4) Sorapods.Launcher (.NET, 原生无黑框启动器)  ->  仓库根目录 Sorapods.exe
    # -----------------------------------------------------------------------
    Write-Step '构建 4/4：Sorapods Launcher (原生无黑框启动器, 单文件, win-x64)'
    $launcherTemp = Join-Path $env:TEMP ('sorapods-launcher-' + [guid]::NewGuid().ToString('N'))
    try {
        & dotnet publish $LauncherProj -c Release -r win-x64 --self-contained false -p:PublishSingleFile=true -p:DebugType=None -p:DebugSymbols=false -o $launcherTemp
        if ($LASTEXITCODE -ne 0) { Fail "dotnet publish (launcher) 失败，退出码 $LASTEXITCODE。" }

        $builtLauncher = Join-Path $launcherTemp 'Sorapods.exe'
        if (-not (Test-Path -LiteralPath $builtLauncher)) { Fail "未找到启动器产物：$builtLauncher" }

        # 仅复制唯一的 Sorapods.exe 到仓库根目录，不散落 .pdb/.dll/.json。
        Copy-Item -LiteralPath $builtLauncher -Destination $RootLauncherExe -Force
    }
    finally {
        if (Test-Path -LiteralPath $launcherTemp) {
            Remove-Item -LiteralPath $launcherTemp -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
    Show-Artifact $RootLauncherExe 'Sorapods.exe (仓库根目录)'
}
catch {
    Fail ("构建异常中止：" + $_.Exception.Message)
}

# ---------------------------------------------------------------------------
# 汇总
# ---------------------------------------------------------------------------
$elapsed = (Get-Date) - $started
Write-Step ('构建完成，用时 {0:N1} 秒' -f $elapsed.TotalSeconds)
Write-Host ('  Bridge 服务 : {0}' -f (Join-Path $DistBridge 'AirPodsBridge.Service.exe'))
Write-Host ('  应用目录     : {0}' -f $DistApp)
Write-Host ('    - sorapodsd.exe      {0}' -f (Get-SizeText (Join-Path $DistApp 'sorapodsd.exe')))
Write-Host ('    - sorapods-winui.exe {0}' -f (Get-SizeText (Join-Path $DistApp 'sorapods-winui.exe')))
Write-Host ('  启动器       : {0}' -f $RootLauncherExe)
Write-Host ('    - Sorapods.exe       {0}' -f (Get-SizeText $RootLauncherExe))
exit 0
