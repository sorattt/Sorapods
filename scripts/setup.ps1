#requires -Version 5.1
param([switch]$CheckOnly, [switch]$ElevationAttempted)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$ps = Join-Path $PSHOME 'powershell.exe'
$driver = Join-Path $env:ProgramFiles 'USBip\usbip.exe'
$launcher = Join-Path $root 'Sorapods.exe'
foreach ($file in 'Install.cmd','Sorapods.exe','dist\app\sorapodsd.exe','dist\app\sorapods-winui.exe','dist\app\coreclr.dll','dist\bridge\AirPodsBridge.Service.exe','scripts\install-usbip.ps1','scripts\install-service.ps1') {
    if (!(Test-Path -LiteralPath (Join-Path $root $file) -PathType Leaf)) { throw "请先完整解压 ZIP，缺少 $file" }
}
if ($CheckOnly) { Write-Host 'Package OK'; exit 0 }
$principal = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
if (!$principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    if ($ElevationAttempted) { throw '未取得管理员权限，安装已停止。请右键 Install.cmd 选择以管理员身份运行。' }
    $arguments = '-NoProfile -ExecutionPolicy Bypass -File "{0}" -ElevationAttempted' -f $PSCommandPath
    $child = Start-Process -FilePath $ps -ArgumentList $arguments -Verb RunAs -Wait -PassThru
    exit $child.ExitCode
}
$mutex = [Threading.Mutex]::new($false, 'Local\Sorapods.Setup')
try { $acquired = $mutex.WaitOne(0) }
catch [Threading.AbandonedMutexException] { $acquired = $true }
if (!$acquired) { throw '安装程序已在运行，请勿重复启动。' }
try {
function Invoke-SetupStep([string]$name) {
    & $ps -NoProfile -ExecutionPolicy Bypass -File (Join-Path $PSScriptRoot $name)
    if ($LASTEXITCODE -ne 0) { throw "$name 执行失败，退出码 $LASTEXITCODE" }
}
$marker = Join-Path $env:LOCALAPPDATA 'Sorapods-setup.boot'
$boot = (Get-CimInstance Win32_OperatingSystem).LastBootUpTime.ToFileTimeUtc().ToString()
if ((Test-Path -LiteralPath $marker) -and ((Get-Content -LiteralPath $marker -Raw).Trim() -eq $boot)) {
    Write-Host '请先重启电脑，登录后继续安装。'
    Read-Host '按回车关闭'
    exit 0
}
if (!(Test-Path -LiteralPath $driver)) {
    if (Test-Path -LiteralPath $marker) { throw '重启后仍未检测到 USBip，已停止自动安装。请检查驱动。' }
    Invoke-SetupStep 'install-usbip.ps1'
    if (!(Test-Path -LiteralPath $driver)) { throw '未检测到 USBip，请检查安装结果。' }
    Set-Content -LiteralPath $marker -Value $boot
    Write-Host '请保留解压目录并重启电脑。若登录后未继续，请重新双击 Install.cmd。'
    $run = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\RunOnce'
    if (!(Test-Path $run)) { New-Item -Path $run | Out-Null }
    New-ItemProperty -Path $run -Name SorapodsSetup -Value ('"{0}" -NoProfile -ExecutionPolicy Bypass -File "{1}"' -f $ps,$PSCommandPath) -PropertyType String -Force | Out-Null
    Read-Host '按回车关闭，然后手动重启'
    exit 0
}
if (Test-Path -LiteralPath $marker) { Remove-Item -LiteralPath $marker }
$service = Get-Service AirPodsBridgeService -ErrorAction SilentlyContinue
if (!$service) {
    Write-Host '安装桥接服务会短暂中断蓝牙连接，请准备有线键鼠。'
    $protected = Join-Path $env:ProgramFiles 'Sorapods'
    New-Item -ItemType Directory -Path "$protected\dist","$protected\scripts" -Force | Out-Null
    Copy-Item -LiteralPath "$root\dist\bridge" -Destination "$protected\dist" -Recurse -Force
    Copy-Item -LiteralPath "$PSScriptRoot\install-service.ps1" -Destination "$protected\scripts" -Force
    & $ps -NoProfile -ExecutionPolicy Bypass -File "$protected\scripts\install-service.ps1"
    if ($LASTEXITCODE -ne 0) { throw '桥接服务安装失败。' }
    $service = Get-Service AirPodsBridgeService
}
if ($service.Status -eq 'Stopped') { Start-Service AirPodsBridgeService }
$service.WaitForStatus('Running',[TimeSpan]::FromSeconds(30))
Start-Process -FilePath $launcher -WorkingDirectory $root
} finally {
    $mutex.ReleaseMutex()
    $mutex.Dispose()
}
