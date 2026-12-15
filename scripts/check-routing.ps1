#requires -Version 5.1
<#
.SYNOPSIS
    Read-only summary of Sorapods experimental routing events in a daemon log.

.DESCRIPTION
    Reads the last -Tail lines and counts only known "routing:" events emitted by
    src/daemon/src/smart_routing.rs and src/daemon/src/main.rs. It reports whether
    the same dual-host session showed a switch in one or both directions.

    Sending a command (sent score, sent state, sent priority list, sent playback
    claim) is never treated as success. A dual-host session starts only on
    "two hosts connected". Disconnects, shutdowns, shared-link ends and daemon
    starts reset the session. The script does not print log lines, addresses,
    user names or paths, and it writes no files.

.PARAMETER Path
    Daemon log to read. Defaults to %LOCALAPPDATA%\Sorapods\daemon.log.

.PARAMETER Tail
    Number of most recent lines to read. Defaults to 3000.

.EXAMPLE
    .\scripts\check-routing.ps1

.EXAMPLE
    .\scripts\check-routing.ps1 -Tail 10000
#>
[CmdletBinding()]
param(
    [string]$Path = (Join-Path -Path $env:LOCALAPPDATA -ChildPath 'Sorapods\daemon.log'),
    [ValidateRange(1, 200000)]
    [int]$Tail = 3000
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$Counts = [ordered]@{
    Total             = 0
    SdpEnabledTrue    = 0
    SdpEnabledFalse   = 0
    SdpFailures       = 0
    SdpChangeFailed   = 0
    SdpRemovalFailed  = 0
    SdpStartupFailed  = 0
    TwoHosts          = 0
    PendingPeer       = 0
    SourceConfirmed   = 0
    SharedLinkEnded   = 0
    SourceLocal       = 0
    SourceRemote      = 0
    SourceIdle        = 0
    PausedTrue        = 0
    PausedFalse       = 0
    ResumedTrue       = 0
    ResumedFalse      = 0
    SentScore         = 0
    SentState         = 0
    SentPriorityList  = 0
    SentPlaybackClaim = 0
    SendFailures      = 0
    Unparsed          = 0
    PreSessionSources = 0
}

$SessionOpen          = $false
$SessionLastDirection = ''
$SessionLR            = 0
$SessionRL            = 0
$SessionCount         = 0
$SessionsBoth         = 0
$SessionsOneWay       = 0
$SessionsNoSwitch     = 0

function Complete-Session {
    if (-not $script:SessionOpen) {
        return
    }
    $script:SessionCount++
    if ($script:SessionLR -gt 0 -and $script:SessionRL -gt 0) {
        $script:SessionsBoth++
    }
    elseif ($script:SessionLR -gt 0 -or $script:SessionRL -gt 0) {
        $script:SessionsOneWay++
    }
    else {
        $script:SessionsNoSwitch++
    }
    $script:SessionOpen          = $false
    $script:SessionLastDirection = ''
    $script:SessionLR            = 0
    $script:SessionRL            = 0
}

$exists = $false
try {
    $exists = Test-Path -LiteralPath $Path -PathType Leaf -ErrorAction Stop
}
catch {
    $exists = $false
}

if (-not $exists) {
    Write-Output 'Sorapods routing log check (read-only)'
    Write-Output 'Log file not found or not readable. Start Sorapods first.'
    exit 2
}

try {
    $lines = @(Get-Content -LiteralPath $Path -Tail $Tail -Encoding UTF8 -ErrorAction Stop)
}
catch {
    Write-Output 'Sorapods routing log check (read-only)'
    Write-Output 'Log file could not be read. Check that the file exists and is accessible.'
    exit 2
}

foreach ($line in $lines) {
    $m = [regex]::Match($line, '(?:^|\s)routing:\s*(.+)$')
    if (-not $m.Success) {
        if ($line -match '=== sorapodsd start ===' -or
            $line -match 'shutdown: releasing AAP driver handle' -or
            $line -match 'cmd received: Shutdown' -or
            $line -match 'run_receiver: disconnect requested' -or
            $line -match 'run_receiver: handshake done' -or
            $line -match 'run_receiver: AirPods no longer connected' -or
            $line -match 'driver/read_loop: channel dropped' -or
            $line -match 'driver/read_loop: exit after' -or
            $line -match 'run_receiver: gave up reaching AirPods') {
            Complete-Session
        }
        continue
    }

    $ev = $m.Groups[1].Value.Trim()
    $Counts['Total']++

    if ($ev -eq 'two hosts connected') {
        $Counts['TwoHosts']++
        Complete-Session
        $SessionOpen          = $true
        $SessionLastDirection = ''
        $SessionLR            = 0
        $SessionRL            = 0
    }
    elseif ($ev -like 'peer pending,*') {
        Complete-Session
        $Counts['PendingPeer']++
    }
    elseif ($ev -eq 'peer confirmed by audio source') {
        $Counts['SourceConfirmed']++
    }
    elseif ($ev -eq 'shared link ended') {
        $Counts['SharedLinkEnded']++
        Complete-Session
    }
    elseif ($ev -eq 'source Local') {
        $Counts['SourceLocal']++
        if ($SessionOpen) {
            if ($SessionLastDirection -eq 'Remote') {
                $SessionRL++
            }
            $SessionLastDirection = 'Local'
        }
        else {
            $Counts['PreSessionSources']++
        }
    }
    elseif ($ev -match '^source Remote( \{ call: (true|false) \})?$') {
        $Counts['SourceRemote']++
        if ($SessionOpen) {
            if ($SessionLastDirection -eq 'Local') {
                $SessionLR++
            }
            $SessionLastDirection = 'Remote'
        }
        else {
            $Counts['PreSessionSources']++
        }
    }
    elseif ($ev -eq 'source Idle') {
        $Counts['SourceIdle']++
        if (-not $SessionOpen) {
            $Counts['PreSessionSources']++
        }
    }
    elseif ($ev -eq 'paused player=true') {
        $Counts['PausedTrue']++
    }
    elseif ($ev -eq 'paused player=false') {
        $Counts['PausedFalse']++
    }
    elseif ($ev -eq 'resumed player=true') {
        $Counts['ResumedTrue']++
    }
    elseif ($ev -eq 'resumed player=false') {
        $Counts['ResumedFalse']++
    }
    elseif ($ev -eq 'sent score') {
        Complete-Session
        $Counts['SentScore']++
    }
    elseif ($ev -eq 'sent state') {
        $Counts['SentState']++
    }
    elseif ($ev -eq 'sent priority list') {
        $Counts['SentPriorityList']++
    }
    elseif ($ev -eq 'sent PC playback claim') {
        $Counts['SentPlaybackClaim']++
    }
    elseif ($ev -match '^(score|state|priority list|PC playback claim) failed:') {
        $Counts['SendFailures']++
    }
    elseif ($ev -eq 'SDP enabled=true') {
        $Counts['SdpEnabledTrue']++
    }
    elseif ($ev -eq 'SDP enabled=false') {
        $Counts['SdpEnabledFalse']++
        Complete-Session
    }
    elseif ($ev -match '^SDP change failed:') {
        $Counts['SdpFailures']++
        $Counts['SdpChangeFailed']++
    }
    elseif ($ev -match '^SDP removal failed:') {
        $Counts['SdpFailures']++
        $Counts['SdpRemovalFailed']++
    }
    elseif ($ev -match '^SDP unavailable at startup') {
        $Counts['SdpFailures']++
        $Counts['SdpStartupFailed']++
        Complete-Session
    }
    else {
        $Counts['Unparsed']++
    }
}

Complete-Session

$knownEvents = $Counts['Total'] - $Counts['Unparsed']

if ($SessionsBoth -gt 0) {
    $verdict = 'BIDIRECTIONAL'
}
elseif ($SessionsOneWay -gt 0) {
    $verdict = 'ONE_WAY'
}
elseif ($SessionCount -gt 0) {
    $verdict = 'DUAL_CONNECTED'
}
elseif ($Counts['PreSessionSources'] -gt 0 -or $Counts['PendingPeer'] -gt 0 -or $Counts['SourceConfirmed'] -gt 0) {
    $verdict = 'INCONCLUSIVE'
}
elseif ($Counts['SdpFailures'] -gt 0 -and $Counts['SentScore'] -eq 0 -and $Counts['SdpEnabledTrue'] -eq 0) {
    $verdict = 'SDP_FAILURE'
}
elseif ($knownEvents -gt 0) {
    $verdict = 'REGISTRATION_ONLY'
}
else {
    $verdict = 'NONE'
}

$sameSession = 'no'
if ($SessionsBoth -gt 0) {
    $sameSession = 'yes'
}

Write-Output 'Sorapods routing log check (read-only)'
Write-Output ('Lines scanned: {0}' -f $lines.Count)
Write-Output ('routing lines: {0}; routing events: {1}' -f $Counts['Total'], $knownEvents)
Write-Output ('  SDP enabled=true: {0}; enabled=false: {1}' -f $Counts['SdpEnabledTrue'], $Counts['SdpEnabledFalse'])
Write-Output ('  SDP failures: {0} (change={1}, removal={2}, startup={3})' -f $Counts['SdpFailures'], $Counts['SdpChangeFailed'], $Counts['SdpRemovalFailed'], $Counts['SdpStartupFailed'])
Write-Output ('  two hosts connected: {0}; shared link ended: {1}' -f $Counts['TwoHosts'], $Counts['SharedLinkEnded'])
Write-Output ('  pending peer: {0}; confirmed by source only: {1}' -f $Counts['PendingPeer'], $Counts['SourceConfirmed'])
Write-Output ('  source Local: {0}; Remote: {1}; Idle: {2}' -f $Counts['SourceLocal'], $Counts['SourceRemote'], $Counts['SourceIdle'])
Write-Output ('  paused player=true: {0}; false: {1}' -f $Counts['PausedTrue'], $Counts['PausedFalse'])
Write-Output ('  resumed player=true: {0}; false: {1}' -f $Counts['ResumedTrue'], $Counts['ResumedFalse'])
Write-Output ('  sent (not proof): score={0}, state={1}, priority-list={2}, playback-claim={3}' -f $Counts['SentScore'], $Counts['SentState'], $Counts['SentPriorityList'], $Counts['SentPlaybackClaim'])
Write-Output ('  send failures: {0}; unparsed routing lines: {1}' -f $Counts['SendFailures'], $Counts['Unparsed'])
Write-Output ('Dual-host sessions: {0} (both directions={1}, one direction={2}, no source change={3})' -f $SessionCount, $SessionsBoth, $SessionsOneWay, $SessionsNoSwitch)
Write-Output ('Same-session Local and Remote switch: {0}' -f $sameSession)
if ($Counts['PreSessionSources'] -gt 0) {
    Write-Output ('Source events before a dual-host marker: {0}' -f $Counts['PreSessionSources'])
}
Write-Output ('Verdict: {0}' -f $verdict)
Write-Output 'Note: log evidence only; confirm the actual audio on the headphones.'
if ($Counts['SdpFailures'] -gt 0) {
    Write-Output 'SDP failure present; registration may be unavailable.'
}
exit 0
