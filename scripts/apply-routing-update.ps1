#requires -Version 5.1
#requires -RunAsAdministrator
# Deploy the staged builds without changing audio profile or device settings.
[CmdletBinding()]
param()
$ErrorActionPreference = 'Stop'
$dist = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..\dist')).Path
$service = 'AirPodsBridgeService'
$log = Join-Path $dist 'routing-install.log'
$backup = Join-Path $dist ('backup-' + (Get-Date -Format 'yyyyMMdd-HHmmss'))
$bridge = Join-Path $dist 'bridge\AirPodsBridge.Service.exe'
$ui = Join-Path $dist 'app\sorapods-winui.exe'
$daemon = Join-Path $dist 'app\sorapodsd.exe'
$files = @('app\sorapods-winui.exe','app\sorapods-winui.dll','app\sorapods-winui.pdb','app\resources.pri','app\sorapodsd.exe',
    'bridge\AirPodsBridge.Service.exe','bridge\AirPodsBridge.Service.dll','bridge\AirPodsBridge.Service.pdb')

function Write-UpdateStatus([string]$Message) {
    Add-Content -LiteralPath $log -Value "$(Get-Date -Format s) $Message"
}

function Stop-ProjectClients {
    foreach ($process in Get-Process -Name sorapods-winui -ErrorAction SilentlyContinue) {
        if ($process.Path -eq $ui) {
            Stop-Process -InputObject $process -Force
            if (!$process.WaitForExit(4000)) { throw 'Sorapods UI still running' }
        }
    }
    foreach ($process in Get-Process -Name sorapodsd -ErrorAction SilentlyContinue) {
        if ($process.Path -ne $daemon) { continue }
        $pipe = [IO.Pipes.NamedPipeClientStream]::new('.', 'Sorapods-cmds', [IO.Pipes.PipeDirection]::Out)
        try {
            $pipe.Connect(800)
            $data = [Text.Encoding]::UTF8.GetBytes('{"cmd":"shutdown"}' + "`n")
            $pipe.Write($data, 0, $data.Length)
        } catch { Write-UpdateStatus 'Daemon did not accept shutdown message' }
        finally { $pipe.Dispose() }
        if (!$process.WaitForExit(2500)) {
            Stop-Process -InputObject $process -Force
            if (!$process.WaitForExit(4000)) { throw 'Sorapods daemon still running' }
        }
    }
}

function Stop-ProjectBridge {
    # Equivalent to ServiceSetup.Stop(keepAdapter: true) in Program.cs.
    # Use SCM directly, without launching a second copy of the service exe.
    Write-UpdateStatus 'Stopping bridge'
    $controller = Get-Service $service
    if ($controller.Status -eq 'Running') {
        $key = [Microsoft.Win32.Registry]::LocalMachine.OpenSubKey('SOFTWARE\AirPodsBridge\Service', $true)
        try {
            $key.SetValue('KeepAdapterOnStop',1,[Microsoft.Win32.RegistryValueKind]::DWord)
            $controller.Stop()
            $controller.WaitForStatus('Stopped', [TimeSpan]::FromSeconds(60))
        } finally {
            $key.SetValue('KeepAdapterOnStop',0,[Microsoft.Win32.RegistryValueKind]::DWord)
            $key.Close()
        }
    }
    Write-UpdateStatus 'Bridge stopped'
}

function Start-ProjectBridge {
    Write-UpdateStatus 'Starting bridge'
    Start-Service -Name $service
    (Get-Service $service).WaitForStatus('Running', [TimeSpan]::FromSeconds(20))
    # The service reports Running before Windows finishes rebuilding the radio.
    Start-Sleep -Seconds 6
}

$clientsStopped = $false
$replacing = $false
try {
    Write-UpdateStatus "Preparing $backup"
    if ((Get-CimInstance Win32_Service -Filter "Name='$service'").PathName.Trim('"') -ne $bridge) {
        throw 'This service is installed in a different directory'
    }
    foreach ($dir in @('app','bridge','next-app','next-bridge','bridge-staging')) {
        $path = Join-Path $dist $dir
        if ((Test-Path -LiteralPath $path) -and ((Get-Item -LiteralPath $path).Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            throw "Unexpected link in $dir"
        }
    }
    New-Item -ItemType Directory -Path $backup | Out-Null
    foreach ($dir in 'app','bridge') { New-Item -ItemType Directory -Path (Join-Path $backup $dir) | Out-Null }
    foreach ($file in $files) {
        if (!(Test-Path -LiteralPath (Join-Path $dist "next-$file") -PathType Leaf)) { throw "Missing new $file" }
        Copy-Item -LiteralPath (Join-Path $dist $file) -Destination (Join-Path $backup $file)
    }
    $clientsStopped = $true
    Write-UpdateStatus 'Backup complete, closing clients'
    Stop-ProjectClients
    Write-UpdateStatus 'Clients closed'
    Stop-ProjectBridge
    $replacing = $true
    foreach ($file in $files) {
        $src = Join-Path $dist "next-$file"
        $dst = Join-Path $dist $file
        Copy-Item -LiteralPath $src -Destination $dst -Force
        if ((Get-FileHash -LiteralPath $src).Hash -ne (Get-FileHash -LiteralPath $dst).Hash) {
            throw "Hash mismatch: $file"
        }
    }
    # Keep the old staged build for reference. The launcher must not later
    # downgrade the service to the previous version.
    $pending = Join-Path $dist 'bridge-staging'
    if (Test-Path -LiteralPath $pending) {
        if ((Resolve-Path -LiteralPath $pending).Path -ne "$dist\bridge-staging") { throw 'Unexpected staging directory' }
        Move-Item -LiteralPath $pending -Destination (Join-Path $backup 'bridge-staging')
    }
    Start-ProjectBridge
    Write-UpdateStatus 'Installed and verified'
} catch {
    Write-UpdateStatus "Update failed: $_"
    if ($replacing) {
        if ((Get-Service $service).Status -ne 'Stopped') { Stop-ProjectBridge }
        foreach ($file in $files) {
            Copy-Item -LiteralPath (Join-Path $backup $file) -Destination (Join-Path $dist $file) -Force
        }
        Write-UpdateStatus 'Restored previous files'
    }
    if ($clientsStopped -and (Get-Service $service).Status -eq 'Stopped') { Start-ProjectBridge }
    throw
} finally {
    if ($clientsStopped) { Write-UpdateStatus 'Ready for client restart' }
}
