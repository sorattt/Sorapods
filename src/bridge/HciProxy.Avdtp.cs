using System.Buffers.Binary;

namespace AirPodsBridge.Service;

/// <summary>
/// HD voice: AirPods do not take Windows' A2DP stream and our voice link at once (a voice link setup times out while
/// it streams). While our voice link is up, Windows' A2DP stream to the pair is held: suspended at the AirPods with our
/// own AVDTP SUSPEND, Windows' media packets dropped (their buffers reported completed), and Windows' own START and
/// SUSPEND answered here; afterwards the stream is started again if Windows still plays. The same hold restarts the
/// stream after the AirPods' mic stops.
/// </summary>
internal sealed partial class HciProxy
{
    private const ushort AvdtpPsm = 0x0019;
    private const byte AvdtpGetCapabilities = 0x02;
    private const byte AvdtpSetConfiguration = 0x03;
    private const byte AvdtpOpen = 0x06;
    private const byte AvdtpStart = 0x07;
    private const byte AvdtpClose = 0x08;
    private const byte AvdtpSuspend = 0x09;
    private const byte AvdtpAbort = 0x0A;
    private const byte AvdtpGetAllCapabilities = 0x0C;
    private const byte AvdtpCategoryMediaCodec = 0x07;
    private const byte A2dpCodecSbc = 0x00;
    private const byte A2dpCodecAac = 0x02;
    private const byte A2dpCodecVendor = 0xFF;
    private const byte AvdtpErrorBadState = 0x31;
    private const long RoutingA2dpWakeCooldownMs = 150;
    private const long RoutingA2dpRestartCooldownMs = 1500;
    private const long WindowsStartPendingGuardMs = 3500;
    private static readonly TimeSpan AvdtpAnswerTimeout = TimeSpan.FromMilliseconds(2500);
    private static readonly TimeSpan AvdtpRejectRetryDelay = TimeSpan.FromMilliseconds(300);

    private bool _lowLatencyMode;

    /// <summary>When true, masks AAC in AVDTP capability replies so Windows negotiates low-latency SBC.</summary>
    public void SetLowLatency(bool on)
    {
        lock (_gate)
        {
            _lowLatencyMode = on;
        }
    }

    /// <summary>
    /// Windows' ACL OUT transfer: notes its AVDTP channels and stream state; true when it must not reach the radio (held
    /// media, or a START/SUSPEND answered here), in which case Windows gets it completed as sent.
    /// </summary>
    public bool FilterWindowsAcl(byte[] packets)
    {
        lock (_gate)
        {
            bool drop = true;
            bool any = false;
            ForEachPacket(packets, (handle, pb, payload) =>
            {
                any = true;
                if (!_links.TryGetValue(handle, out Link? link) || !OnWindowsPacketLocked(link, pb, payload))
                {
                    drop = false;
                }
            });
            if (!any || !drop)
            {
                return false;
            }
            ForEachPacket(packets, (handle, _, _) => CompleteDroppedLocked(handle));
            return true;
        }
    }

    // True when the packet is dropped.
    private bool OnWindowsPacketLocked(Link link, int pb, ReadOnlySpan<byte> payload)
    {
        if (pb == 1)
        {
            return link.DroppingPdu;
        }
        link.DroppingPdu = false;
        if (payload.Length < 4)
        {
            return false;
        }
        ushort cid = BinaryPrimitives.ReadUInt16LittleEndian(payload[2..]);
        ReadOnlySpan<byte> data = payload[4..];
        if (cid == 0x0001)
        {
            NoteWindowsSignalingLocked(link, data);
            NoteWindowsRfcommLocked(link, data);
            return false;
        }
        if (link.Avdtp is not { } a)
        {
            return false;
        }
        if (cid == a.MediaRemote && (link.A2dpHeld || link.PeerA2dpHeld))
        {
            if (link.PeerA2dpHeld && ++a.PeerDroppedMediaPackets == 1)
            {
                Log.Info("a2dp", $"{link.Address:X12}: peer-held media drop active (synthetic 0x13 completions flowing)");
            }
            link.DroppingPdu = BinaryPrimitives.ReadUInt16LittleEndian(payload) + 4 > payload.Length;
            return true;
        }
        if (cid != a.SignalRemote || data.Length < 2 || (data[0] & 0x0F) != 0)
        {
            // Not a single-packet AVDTP command.
            return false;
        }
        byte label = (byte)(data[0] >> 4);
        byte signal = (byte)(data[1] & 0x3F);
        a.LastWindowsLabel = label;
        if (signal is AvdtpSetConfiguration or AvdtpOpen or AvdtpStart or AvdtpSuspend && data.Length >= 3)
        {
            a.Seid = (byte)(data[2] >> 2);
        }
        if (signal == AvdtpSetConfiguration && data.Length >= 4)
        {
            string codec = DescribeCodecFromCapabilities(data[4..]);
            Log.Info("a2dp", $"{link.Address:X12}: Windows AVDTP SET_CONFIGURATION SEID {a.Seid} codec={codec} (low-latency={_lowLatencyMode})");
        }
        switch (signal)
        {
            case AvdtpStart:
                a.WindowsStreaming = true;
                a.PendingRoutingStart = false;
                a.RoutingStartRetries = 0;
                a.RetryGeneration++;
                bool peerOwnedHold = !link.A2dpHeld && !a.Streaming
                    && _routingClients.ContainsValue(link.Address)
                    && _peerAudioHoldClients.ContainsValue(link.Address);
                Log.Info("a2dp", $"{link.Address:X12}: Windows AVDTP START SEID {a.Seid} (pb={pb} label={label} hex={Convert.ToHexString(data[..Math.Min(data.Length, 8)])}){(link.A2dpHeld ? " (held)" : peerOwnedHold ? " (peer-owned, held for AAP Claim)" : link.PeerA2dpHeld ? " (clearing peer hold)" : "")}");
                if (link.A2dpHeld)
                {
                    a.WindowsStartPending = false;
                    AnswerWindowsLocked(link, a, label, signal);
                    return true;
                }
                if (peerOwnedHold)
                {
                    a.WindowsStartPending = false;
                    a.Streaming = false;
                    link.PeerA2dpHeld = true;
                    AnswerWindowsLocked(link, a, label, signal);
                    return true;
                }
                if (link.PeerA2dpHeld)
                {
                    FlushPeerDropSummaryLocked(link, a, "Windows START");
                    link.PeerA2dpHeld = false;
                }
                if (link.PowerMode == 2)
                {
                    ExitSniffModeLocked(link, "Windows AVDTP START");
                }
                // Wait for AirPods' AVDTP Accept before marking Streaming=true so
                // RestartA2dp never injects a colliding SUSPEND/START mid-transaction.
                a.WindowsStartPending = true;
                a.WindowsStartSentAt = Environment.TickCount64;
                a.Streaming = false;
                break;
            case AvdtpSuspend:
                a.WindowsStreaming = false;
                a.WindowsStartPending = false;
                a.PendingRoutingStart = false;
                a.RoutingStartRetries = 0;
                a.RetryGeneration++;
                Log.Info("a2dp", $"{link.Address:X12}: Windows AVDTP SUSPEND SEID {a.Seid} (pb={pb} label={label} hex={Convert.ToHexString(data[..Math.Min(data.Length, 8)])}){(link.A2dpHeld ? " (held)" : link.PeerA2dpHeld ? " (peer-held, answered here)" : "")}");
                if (link.A2dpHeld)
                {
                    AnswerWindowsLocked(link, a, label, signal);
                    return true;
                }
                if (link.PeerA2dpHeld)
                {
                    FlushPeerDropSummaryLocked(link, a, "Windows SUSPEND");
                    link.PeerA2dpHeld = false;
                    a.Streaming = false;
                    AnswerWindowsLocked(link, a, label, signal);
                    return true;
                }
                a.Streaming = false;
                break;
            case AvdtpClose:
            case AvdtpAbort:
                FlushPeerDropSummaryLocked(link, a, signal == AvdtpAbort ? "Windows ABORT" : "Windows CLOSE");
                a.WindowsStreaming = false;
                a.WindowsStartPending = false;
                a.Streaming = false;
                a.PendingRoutingStart = false;
                a.RoutingStartRetries = 0;
                a.RetryGeneration++;
                link.PeerA2dpHeld = false;
                Log.Info("a2dp", $"{link.Address:X12}: Windows AVDTP {(signal == AvdtpAbort ? "ABORT" : "CLOSE")} SEID {a.Seid} (pb={pb} label={label})");
                break;
        }
        return false;
    }

    // L2CAP Connection Request / Response from Windows: which channels carry AVDTP (signaling first, then media).
    private void NoteWindowsSignalingLocked(Link link, ReadOnlySpan<byte> sig)
    {
        for (int at = 0; at + 4 <= sig.Length;)
        {
            byte code = sig[at];
            byte id = sig[at + 1];
            int length = BinaryPrimitives.ReadUInt16LittleEndian(sig[(at + 2)..]);
            ReadOnlySpan<byte> d = sig.Slice(at + 4, Math.Min(length, sig.Length - at - 4));
            if (code == 0x02 && d.Length >= 4 && BinaryPrimitives.ReadUInt16LittleEndian(d) == AvdtpPsm)
            {
                link.AvdtpRequests[id] = BinaryPrimitives.ReadUInt16LittleEndian(d[2..]);
            }
            else if (code == 0x03 && d.Length >= 8 && BinaryPrimitives.ReadUInt16LittleEndian(d[4..]) == 0
                && link.AvdtpIncoming.Remove(BinaryPrimitives.ReadUInt16LittleEndian(d[2..])))
            {
                // Windows accepted the AirPods' AVDTP channel: DCID is Windows' end, SCID theirs.
                AddAvdtpChannel(link, BinaryPrimitives.ReadUInt16LittleEndian(d), BinaryPrimitives.ReadUInt16LittleEndian(d[2..]));
            }
            else if (code == 0x06 && d.Length >= 4 && link.Avdtp is { } closing)
            {
                // Windows closed an AVDTP L2CAP channel: DCID is remote, SCID is local.
                OnAvdtpChannelClosedLocked(link, closing, BinaryPrimitives.ReadUInt16LittleEndian(d[2..]), BinaryPrimitives.ReadUInt16LittleEndian(d), "Windows");
            }
            at += 4 + length;
        }
    }

    /// <summary>
    /// Inbound L2CAP signaling for Windows (each command in the start of the PDU): the AirPods' side of AVDTP channels.
    /// </summary>
    private void NoteInboundSignalingLocked(Link link, ReadOnlySpan<byte> sig)
    {
        for (int at = 0; at + 8 <= sig.Length;)
        {
            byte code = sig[at];
            byte id = sig[at + 1];
            int length = BinaryPrimitives.ReadUInt16LittleEndian(sig[(at + 2)..]);
            ReadOnlySpan<byte> d = sig.Slice(at + 4, Math.Min(length, sig.Length - at - 4));
            at += 4 + length;
            if (d.Length < 4)
            {
                continue;
            }
            if (code == 0x03 && d.Length >= 6 && link.AvdtpRequests.TryGetValue(id, out ushort local))
            {
                // Connection Response to Windows' request: DCID is the AirPods' end. A pending one (result 1) is
                // followed by the final one with the same identifier; a refused one opens no channel.
                ushort result = BinaryPrimitives.ReadUInt16LittleEndian(d[4..]);
                if (result != 1)
                {
                    link.AvdtpRequests.Remove(id);
                }
                if (result == 0)
                {
                    AddAvdtpChannel(link, local, BinaryPrimitives.ReadUInt16LittleEndian(d));
                }
            }
            else if (code == 0x02 && BinaryPrimitives.ReadUInt16LittleEndian(d) == AvdtpPsm)
            {
                link.AvdtpIncoming.Add(BinaryPrimitives.ReadUInt16LittleEndian(d[2..]));
            }
            else
            {
                if (code == 0x06 && d.Length >= 4 && link.Avdtp is { } closing)
                {
                    // AirPods closed an AVDTP L2CAP channel: DCID is local, SCID is remote.
                    OnAvdtpChannelClosedLocked(link, closing, BinaryPrimitives.ReadUInt16LittleEndian(d), BinaryPrimitives.ReadUInt16LittleEndian(d[2..]), "AirPods");
                }
                NoteInboundRfcommLocked(link, code, id, d);
            }
        }
    }

    private void OnAvdtpChannelClosedLocked(Link link, AvdtpState a, ushort localCid, ushort remoteCid, string who)
    {
        if ((a.SignalLocal != 0 && localCid == a.SignalLocal) || (a.SignalRemote != 0 && remoteCid == a.SignalRemote))
        {
            FlushPeerDropSummaryLocked(link, a, $"{who} closed AVDTP signaling");
            link.Avdtp = null;
            link.PeerA2dpHeld = false;
            EndA2dpRestartLocked(link);
            Log.Info("a2dp", $"{link.Address:X12}: {who} closed AVDTP signaling 0x{localCid:X4}/0x{remoteCid:X4}");
        }
        else if ((a.MediaLocal != 0 && localCid == a.MediaLocal) || (a.MediaRemote != 0 && remoteCid == a.MediaRemote))
        {
            FlushPeerDropSummaryLocked(link, a, $"{who} closed AVDTP media");
            a.MediaLocal = 0;
            a.MediaRemote = 0;
            a.Streaming = false;
            a.WindowsStreaming = false;
            a.WindowsStartPending = false;
            a.PendingRoutingStart = false;
            a.RoutingStartRetries = 0;
            link.PeerA2dpHeld = false;
            Log.Info("a2dp", $"{link.Address:X12}: {who} closed AVDTP media 0x{localCid:X4}/0x{remoteCid:X4}");
        }
    }

    private static void FlushPeerDropSummaryLocked(Link link, AvdtpState a, string why)
    {
        if (a.PeerDroppedMediaPackets > 0)
        {
            Log.Info("a2dp", $"{link.Address:X12}: peer-held dropped {a.PeerDroppedMediaPackets} Windows media packet(s) before {why}");
            a.PeerDroppedMediaPackets = 0;
        }
    }

    private void AddAvdtpChannel(Link link, ushort local, ushort remote)
    {
        if (link.Avdtp is not { } a || a.MediaRemote != 0)
        {
            // A new signaling channel starts a new stream session; no answer ends a restart of the old one any more.
            link.Avdtp = new AvdtpState { SignalLocal = local, SignalRemote = remote };
            link.PeerA2dpHeld = false;
            EndA2dpRestartLocked(link);
            Log.Info("a2dp", $"{link.Address:X12}: AVDTP signaling 0x{local:X4}/0x{remote:X4}");
            return;
        }
        a.MediaLocal = local;
        a.MediaRemote = remote;
        Log.Info("a2dp", $"{link.Address:X12}: AVDTP media 0x{local:X4}/0x{remote:X4}");
    }

    // Read-only observation of inbound AVDTP signaling forwarded to Windows so our
    // Streaming state and logs reflect AirPods-initiated SUSPEND/START/CLOSE or rejects.
    private static void NoteInboundAvdtpLocked(Link link, AvdtpState a, ReadOnlySpan<byte> data)
    {
        if (data.Length < 2 || (data[0] & 0x0C) != 0)
        {
            if (data.Length > 0)
            {
                Log.Info("a2dp", $"{link.Address:X12}: AirPods AVDTP non-single/short frame ({data.Length} bytes, hex={Convert.ToHexString(data[..Math.Min(data.Length, 8)])})");
            }
            return;
        }
        byte label = (byte)(data[0] >> 4);
        byte msgType = (byte)(data[0] & 0x03);
        byte signal = (byte)(data[1] & 0x3F);
        string hex = Convert.ToHexString(data[..Math.Min(data.Length, 8)]);
        if (msgType == 0x00)
        {
            switch (signal)
            {
                case AvdtpSuspend:
                    a.Streaming = false;
                    a.WindowsStreaming = false;
                    a.WindowsStartPending = false;
                    Log.Info("a2dp", $"{link.Address:X12}: AirPods AVDTP SUSPEND SEID {a.Seid} (label={label} hex={hex})");
                    break;
                case AvdtpStart:
                    a.Streaming = true;
                    a.WindowsStreaming = true;
                    a.WindowsStartPending = false;
                    a.PendingRoutingStart = false;
                    a.RoutingStartRetries = 0;
                    a.RetryGeneration++;
                    link.PeerA2dpHeld = false;
                    Log.Info("a2dp", $"{link.Address:X12}: AirPods AVDTP START SEID {a.Seid} (label={label} hex={hex})");
                    break;
                case AvdtpClose:
                case AvdtpAbort:
                    a.Streaming = false;
                    a.WindowsStreaming = false;
                    a.WindowsStartPending = false;
                    a.PendingRoutingStart = false;
                    a.RoutingStartRetries = 0;
                    a.RetryGeneration++;
                    link.PeerA2dpHeld = false;
                    Log.Info("a2dp", $"{link.Address:X12}: AirPods AVDTP {(signal == AvdtpAbort ? "ABORT" : "CLOSE")} SEID {a.Seid} (label={label} hex={hex})");
                    break;
            }
        }
        else if (msgType == 0x02 && signal is AvdtpStart or AvdtpSuspend or AvdtpClose or AvdtpAbort)
        {
            if (signal == AvdtpStart)
            {
                long rtt = a.WindowsStartPending ? Environment.TickCount64 - a.WindowsStartSentAt : -1;
                a.WindowsStartPending = false;
                a.Streaming = true;
                a.WindowsStreaming = true;
                Log.Info("a2dp", $"{link.Address:X12}: AirPods accepted Windows AVDTP sig=0x{signal:X2} (label={label} hex={hex}{(rtt >= 0 ? $" rtt={rtt}ms" : "")})");
            }
            else
            {
                a.WindowsStartPending = false;
                a.Streaming = false;
                Log.Info("a2dp", $"{link.Address:X12}: AirPods accepted Windows AVDTP sig=0x{signal:X2} (label={label} hex={hex})");
            }
        }
        else if (msgType == 0x03)
        {
            byte error = data.Length > 3 && signal is AvdtpStart or AvdtpSuspend ? data[3] : (data.Length > 2 ? data[2] : (byte)0);
            if (signal == AvdtpStart)
            {
                a.WindowsStartPending = false;
                a.Streaming = false;
                a.WindowsStreaming = false;
                Log.Warn("a2dp", $"{link.Address:X12}: AirPods rejected Windows AVDTP START SEID {a.Seid} (error 0x{error:X2}, label={label} hex={hex})");
            }
            else if (signal == AvdtpSuspend)
            {
                Log.Warn("a2dp", $"{link.Address:X12}: AirPods rejected Windows AVDTP SUSPEND SEID {a.Seid} (error 0x{error:X2}, label={label} hex={hex})");
            }
            else
            {
                Log.Warn("a2dp", $"{link.Address:X12}: AirPods rejected Windows AVDTP sig=0x{signal:X2} (error 0x{error:X2}, label={label} hex={hex})");
            }
        }
        else if (msgType == 0x01)
        {
            if (signal == AvdtpStart)
            {
                a.WindowsStartPending = false;
                a.Streaming = false;
                a.WindowsStreaming = false;
            }
            Log.Warn("a2dp", $"{link.Address:X12}: AirPods AVDTP GENERAL_REJECT sig=0x{signal:X2} (label={label} hex={hex})");
        }
    }

    // In dual-host shared routing mode (or while our voice link already holds A2DP), absorb
    // AirPods-initiated AVDTP SUSPEND while Windows is streaming so Windows' btha2dp/Intel SST pin
    // never enters a dead remote-suspended state; likewise absorb AirPods-initiated AVDTP START
    // while PeerA2dpHeld is active (Windows already believes it streams and would reject START).
    private bool IsPeerAvdtpControlToAbsorbLocked(Link link, ushort cid, ReadOnlySpan<byte> l2data)
    {
        if (link.Avdtp is not { WindowsStreaming: true } a || cid != a.SignalLocal
            || l2data.Length < 2 || (l2data[0] & 0x0F) != 0x00)
        {
            return false;
        }
        byte signal = (byte)(l2data[1] & 0x3F);
        return (signal == AvdtpSuspend && (_routingClients.ContainsValue(link.Address) || link.A2dpHeld))
            || (signal == AvdtpStart && link.PeerA2dpHeld);
    }

    private void OnPeerAvdtpControlLocked(Link link, ReadOnlySpan<byte> l2data)
    {
        AvdtpState a = link.Avdtp!;
        byte label = (byte)(l2data[0] >> 4);
        byte signal = (byte)(l2data[1] & 0x3F);
        string hex = Convert.ToHexString(l2data[..Math.Min(l2data.Length, 8)]);
        if (signal == AvdtpStart)
        {
            FlushPeerDropSummaryLocked(link, a, "AirPods START");
            a.Streaming = true;
            a.PendingRoutingStart = false;
            a.RoutingStartRetries = 0;
            a.RetryGeneration++;
            link.PeerA2dpHeld = false;
            Log.Info("a2dp", $"{link.Address:X12}: AirPods AVDTP START SEID {a.Seid} accepted here (releasing peer hold, label={label} hex={hex})");
            SendL2capLocked(link, a.SignalRemote, [(byte)((label << 4) | 0x02), AvdtpStart]);
            return;
        }
        a.Streaming = false;
        // If our own voice link / restart already holds A2DP, do NOT also set PeerA2dpHeld,
        // otherwise ReleaseA2dpLocked would stay blocked after the voice link ends.
        if (!link.A2dpHeld)
        {
            link.PeerA2dpHeld = true;
        }
        Log.Info("a2dp", $"{link.Address:X12}: AirPods AVDTP SUSPEND SEID {a.Seid} accepted here ({(link.A2dpHeld ? "already held for voice" : "holding Windows stream for handoff")}, label={label} hex={hex})");
        SendL2capLocked(link, a.SignalRemote, [(byte)((label << 4) | 0x02), AvdtpSuspend]);
    }

    private void ReleasePeerA2dpHoldLocked(ulong address)
    {
        if (FindLinkLocked(address) is not { PeerA2dpHeld: true } link)
        {
            return;
        }
        if (link.Avdtp is { } heldAvdtp)
        {
            FlushPeerDropSummaryLocked(link, heldAvdtp, "shared routing ended");
        }
        link.PeerA2dpHeld = false;
        if (!link.A2dpHeld && !link.CallAudio && link.Voice is null
            && link.Avdtp is { WindowsStreaming: true, Streaming: false, Seid: > 0, OwnLabel: < 0 } a)
        {
            Log.Info("a2dp", $"{link.Address:X12}: shared routing ended — restoring held A2DP stream for SEID {a.Seid}");
            SendOwnAvdtpLocked(link, a, AvdtpStart);
        }
    }

    // An inbound AVDTP response to our own SUSPEND or START: never reaches Windows.
    private static bool IsOwnAvdtpAnswer(Link link, ushort cid, ReadOnlySpan<byte> l2data) =>
        link.Avdtp is { OwnLabel: >= 0 } a && cid == a.SignalLocal && l2data.Length >= 2
        && l2data[0] >> 4 == a.OwnLabel && (l2data[0] & 0x03) is 0x01 or 0x02 or 0x03;

    // Inbound AVDTP GET_(ALL_)CAPABILITIES Response Accept destined for Windows that must be inspected
    // when low-latency mode is enabled so AAC endpoints can be masked before reaching Windows.
    private bool IsLowLatencyAvdtpInspectLocked(Link link, ushort cid, ReadOnlySpan<byte> l2data) =>
        _lowLatencyMode && link.Avdtp is { } a && cid == a.SignalLocal && l2data.Length >= 2
        && (l2data[0] & 0x0F) == 0x02
        && (l2data[1] & 0x3F) is AvdtpGetCapabilities or AvdtpGetAllCapabilities;

    private void OnInboundAvdtpLocked(Link link, byte[] pdu)
    {
        ushort cid = BinaryPrimitives.ReadUInt16LittleEndian(pdu.AsSpan(2));
        if (IsOwnAvdtpAnswer(link, cid, pdu.AsSpan(4)))
        {
            OnOwnAvdtpAnswerLocked(link, pdu.AsSpan(4));
            return;
        }
        if (IsPeerAvdtpControlToAbsorbLocked(link, cid, pdu.AsSpan(4)))
        {
            OnPeerAvdtpControlLocked(link, pdu.AsSpan(4));
            return;
        }
        if (_lowLatencyMode && pdu.Length > 6 && MaskAacCapability(pdu.AsSpan(6)))
        {
            Log.Info("a2dp", $"{link.Address:X12}: low-latency mode masked AAC capability -> forcing SBC");
        }
        ForwardInboundPduToWindowsLocked(link, pdu);
    }

    // Rewrites an A2DP MPEG-2,4 AAC Media Codec capability TLV (category 0x07, codecType 0x02, LOSC >= 8)
    // in place to an unsupported Non-A2DP vendor codec (codecType 0xFF, vendor 0, codec 0xFFFF) of the
    // exact same length so Windows skips the AAC SEP cleanly and selects SBC without error retries.
    internal static bool MaskAacCapability(Span<byte> caps)
    {
        bool masked = false;
        int pos = 0;
        while (pos + 2 <= caps.Length)
        {
            byte cat = caps[pos];
            byte losc = caps[pos + 1];
            int valStart = pos + 2;
            int next = valStart + losc;
            if (next > caps.Length)
            {
                break;
            }
            if (cat == AvdtpCategoryMediaCodec && losc >= 8
                && (caps[valStart] >> 4) == 0x00 && caps[valStart + 1] == A2dpCodecAac)
            {
                caps[valStart + 1] = A2dpCodecVendor;
                caps[valStart + 2] = 0x00;
                caps[valStart + 3] = 0x00;
                caps[valStart + 4] = 0x00;
                caps[valStart + 5] = 0x00;
                caps[valStart + 6] = 0xFF;
                caps[valStart + 7] = 0xFF;
                if (losc > 8)
                {
                    caps.Slice(valStart + 8, losc - 8).Clear();
                }
                masked = true;
            }
            pos = next;
        }
        return masked;
    }

    private static string DescribeCodecFromCapabilities(ReadOnlySpan<byte> caps)
    {
        int pos = 0;
        while (pos + 2 <= caps.Length)
        {
            byte cat = caps[pos];
            byte losc = caps[pos + 1];
            int valStart = pos + 2;
            int next = valStart + losc;
            if (next > caps.Length)
            {
                break;
            }
            if (cat == AvdtpCategoryMediaCodec && losc >= 2)
            {
                return caps[valStart + 1] switch
                {
                    A2dpCodecSbc => "SBC",
                    A2dpCodecAac => "AAC",
                    A2dpCodecVendor => "Vendor(0xFF)",
                    byte other => $"0x{other:X2}",
                };
            }
            pos = next;
        }
        return "unknown";
    }

    private void ForwardInboundPduToWindowsLocked(Link link, byte[] pdu)
    {
        int maxPayload = Math.Max(48, _aclMaxLength);
        int offset = 0;
        while (offset < pdu.Length)
        {
            int chunk = Math.Min(maxPayload, pdu.Length - offset);
            ushort pb = offset == 0 ? (ushort)(0b10 << 12) : (ushort)(0b01 << 12);
            var frame = new byte[4 + chunk];
            BinaryPrimitives.WriteUInt16LittleEndian(frame, (ushort)((link.Handle & 0x0FFF) | pb));
            BinaryPrimitives.WriteUInt16LittleEndian(frame.AsSpan(2), (ushort)chunk);
            pdu.AsSpan(offset, chunk).CopyTo(frame.AsSpan(4));
            _aclOut.Add(frame);
            _aclOut.End();
            offset += chunk;
        }
        NotifyAclOutLocked();
    }

    private void OnOwnAvdtpAnswerLocked(Link link, ReadOnlySpan<byte> l2data)
    {
        AvdtpState a = link.Avdtp!;
        a.OwnLabel = -1;
        byte msgType = (byte)(l2data[0] & 0x03);
        bool accepted = msgType == 0x02;
        byte signal = (byte)(l2data[1] & 0x3F);
        // AVDTP START/SUSPEND Response Reject carries [hdr, sig, failed_seid<<2, error_code].
        byte error = l2data.Length > 3 && signal is AvdtpStart or AvdtpSuspend ? l2data[3] : (l2data.Length > 2 ? l2data[2] : (byte)0);
        string outcome = msgType switch
        {
            0x02 => "accepted",
            0x01 => "general-reject",
            _ => $"rejected, error 0x{error:X2}",
        };
        Log.Info("a2dp", $"{link.Address:X12}: our AVDTP {(signal == AvdtpSuspend ? "SUSPEND" : "START")} {outcome} (hex={Convert.ToHexString(l2data[..Math.Min(l2data.Length, 8)])})");
        if (signal == AvdtpSuspend)
        {
            // During an explicit A2DP restart, BAD_STATE (0x31) means the AirPods sink
            // is already not streaming — treat it as stopped so EndA2dpRestartLocked
            // sends AVDTP START (unless Windows already has a START in flight).
            bool alreadyStopped = !accepted && link.A2dpRestart && error == AvdtpErrorBadState;
            a.Streaming = !(accepted || alreadyStopped);
            ContinueVoiceAfterSuspendLocked(link);
            if (a.WindowsStartPending)
            {
                link.A2dpRestart = false;
                link.A2dpHeld = false;
            }
            else
            {
                if (accepted && !link.A2dpHeld && a.WindowsStreaming)
                {
                    // The voice link ended while our SUSPEND was on its way: Windows still plays.
                    SendOwnAvdtpLocked(link, a, AvdtpStart);
                }
                EndA2dpRestartLocked(link);
            }
        }
        else if (accepted)
        {
            FlushPeerDropSummaryLocked(link, a, "our AVDTP START accepted");
            a.Streaming = true;
            a.PendingRoutingStart = false;
            a.RoutingStartRetries = 0;
            a.RetryGeneration++;
            link.PeerA2dpHeld = false;
            if (!a.WindowsStreaming || link.A2dpHeld)
            {
                // Windows suspended or a voice link started while our AVDTP START was in flight:
                // suspend the AirPods sink right away so both sides stay in sync.
                SendOwnAvdtpLocked(link, a, AvdtpSuspend);
            }
        }
        else
        {
            MaybeRetryRoutingStartLocked(link, a, outcome, delayed: true);
        }
    }

    /// <summary>
    /// Holds the pair's A2DP stream for a voice link: true when a SUSPEND went out and the voice link waits for its
    /// answer (<see cref="ContinueVoiceAfterSuspendLocked"/>), false when it may start at once.
    /// </summary>
    private bool HoldA2dpLocked(Link link)
    {
        link.A2dpHeld = true;
        if (link.Avdtp is not { Streaming: true, Seid: > 0 } a)
        {
            return false;
        }
        SendOwnAvdtpLocked(link, a, AvdtpSuspend);
        return true;
    }

    // Lets the stream play again after a voice link: started again at the AirPods if Windows still plays.
    private void ReleaseA2dpLocked(Link link)
    {
        if (!link.A2dpHeld)
        {
            return;
        }
        link.A2dpHeld = false;
        if (link.Avdtp is { } a && !link.PeerA2dpHeld && a.WindowsStreaming && !a.Streaming && a.Seid > 0)
        {
            SendOwnAvdtpLocked(link, a, AvdtpStart);
        }
    }

    private void SendOwnAvdtpLocked(Link link, AvdtpState a, byte signal)
    {
        // A label Windows is unlikely to use next, rotated per command so a late reply to a timed-out
        // command is never mistaken for the retry's answer.
        int sent = ++a.OwnSent;
        int candidate = (a.LastWindowsLabel + 8 + (sent % 6)) & 0x0F;
        if (candidate == a.LastWindowsLabel || candidate == ((a.LastWindowsLabel + 1) & 0x0F))
        {
            candidate = (a.LastWindowsLabel + 8) & 0x0F;
        }
        a.OwnLabel = candidate;
        byte[] cmd = [(byte)(a.OwnLabel << 4), signal, (byte)(a.Seid << 2)];
        Log.Info("a2dp", $"{link.Address:X12}: our AVDTP {(signal == AvdtpSuspend ? "SUSPEND" : "START")} for SEID {a.Seid} (label={a.OwnLabel} hex={Convert.ToHexString(cmd)} cid=0x{a.SignalRemote:X4})");
        SendL2capLocked(link, a.SignalRemote, cmd);
        _ = OwnAvdtpTimeoutAsync(link, a, signal, sent);
    }

    // No answer in time: the label is freed (else Windows' answer with it would be taken for ours). A SUSPEND counts as
    // done, so the stream is started again afterwards (a START to a stream that still plays is only refused).
    private async Task OwnAvdtpTimeoutAsync(Link link, AvdtpState a, byte signal, int sent)
    {
        await Task.Delay(AvdtpAnswerTimeout).ConfigureAwait(false);
        lock (_gate)
        {
            if (link.Avdtp != a || a.OwnLabel < 0 || a.OwnSent != sent
                || !_links.TryGetValue(link.Handle, out Link? current) || current != link)
            {
                return;
            }
            Log.Warn("a2dp", $"{link.Address:X12}: no answer to our AVDTP {(signal == AvdtpSuspend ? "SUSPEND" : "START")} (label={a.OwnLabel})");
            a.OwnLabel = -1;
            if (signal == AvdtpSuspend)
            {
                a.Streaming = false;
                ContinueVoiceAfterSuspendLocked(link);
                EndA2dpRestartLocked(link);
            }
            else
            {
                MaybeRetryRoutingStartLocked(link, a, "timeout", delayed: false);
            }
        }
    }

    private void MaybeRetryRoutingStartLocked(Link link, AvdtpState a, string why, bool delayed)
    {
        // On an explicit Reject (e.g. BAD_STATE / SEP_IN_USE right as the peer releases),
        // retry once after a short settle delay; on a 2.5 s timeout, retry at most once
        // and only if a newer routing wake explicitly queued behind the timed-out command.
        bool retryWanted = delayed ? (a.PendingRoutingStart || link.PeerA2dpHeld) : a.PendingRoutingStart;
        if (!retryWanted || a.RoutingStartRetries >= 1
            || link.A2dpHeld || link.CallAudio || link.Voice is not null
            || !a.WindowsStreaming || (a.Streaming && !link.PeerA2dpHeld) || a.Seid == 0)
        {
            a.PendingRoutingStart = false;
            return;
        }
        a.PendingRoutingStart = false;
        a.RoutingStartRetries++;
        if (delayed)
        {
            int gen = ++a.RetryGeneration;
            Log.Info("a2dp", $"{link.Address:X12}: scheduling routing AVDTP START retry #{a.RoutingStartRetries} in {AvdtpRejectRetryDelay.TotalMilliseconds:0} ms after {why} for SEID {a.Seid}");
            _ = RetryRoutingStartAfterDelayAsync(link, a, gen, why);
            return;
        }
        Log.Info("a2dp", $"{link.Address:X12}: retrying routing AVDTP START #{a.RoutingStartRetries} after {why} for SEID {a.Seid}");
        SendOwnAvdtpLocked(link, a, AvdtpStart);
    }

    private async Task RetryRoutingStartAfterDelayAsync(Link link, AvdtpState a, int generation, string why)
    {
        await Task.Delay(AvdtpRejectRetryDelay).ConfigureAwait(false);
        lock (_gate)
        {
            if (link.Avdtp != a || a.RetryGeneration != generation || a.OwnLabel >= 0
                || !_links.TryGetValue(link.Handle, out Link? current) || current != link
                || link.A2dpHeld || link.CallAudio || link.Voice is not null
                || !a.WindowsStreaming || (a.Streaming && !link.PeerA2dpHeld) || a.Seid == 0)
            {
                return;
            }
            if (link.PowerMode == 2)
            {
                ExitSniffModeLocked(link, "routing A2DP retry");
            }
            Log.Info("a2dp", $"{link.Address:X12}: sending delayed routing AVDTP START retry #{a.RoutingStartRetries} after {why} for SEID {a.Seid}");
            SendOwnAvdtpLocked(link, a, AvdtpStart);
        }
    }

    /// <summary>
    /// Wakes a peer-suspended/inactive A2DP stream with AVDTP START while Windows streams, or when
    /// <paramref name="forceBounce"/> is true also bounces an active stream via AVDTP SUSPEND -> START.
    /// </summary>
    public void RestartA2dp(ulong address, bool forceBounce = true)
    {
        lock (_gate)
        {
            if (FindLinkLocked(address) is not { } link)
            {
                if (forceBounce)
                {
                    Log.Info("a2dp", $"{address:X12}: routing A2DP restart skipped (no ACL link)");
                }
                return;
            }
            if (link.A2dpHeld || link.CallAudio || link.Voice is not null)
            {
                if (forceBounce)
                {
                    Log.Info("a2dp", $"{link.Address:X12}: routing A2DP restart skipped (held={link.A2dpHeld} call={link.CallAudio} voice={link.Voice is not null})");
                }
                return;
            }
            if (link.Avdtp is not { Seid: > 0 } a)
            {
                if (forceBounce)
                {
                    Log.Info("a2dp", $"{link.Address:X12}: routing A2DP restart skipped (AVDTP not ready)");
                }
                return;
            }
            if (!a.WindowsStreaming)
            {
                if (forceBounce)
                {
                    Log.Info("a2dp", $"{link.Address:X12}: routing A2DP restart skipped (WindowsStreaming=False, Streaming={a.Streaming})");
                }
                return;
            }
            if (link.PowerMode == 2)
            {
                ExitSniffModeLocked(link, "routing A2DP");
            }
            long now = Environment.TickCount64;
            if (a.WindowsStartPending)
            {
                long age = now - a.WindowsStartSentAt;
                if (age < WindowsStartPendingGuardMs)
                {
                    Log.Info("a2dp", $"{link.Address:X12}: routing A2DP restart skipped (Windows AVDTP START pending {age} ms)");
                    return;
                }
                a.WindowsStartPending = false;
            }
            if (a.OwnLabel >= 0)
            {
                if ((!a.Streaming || link.PeerA2dpHeld)
                    && (a.LastRoutingRestartAt == 0 || now - a.LastRoutingRestartAt >= RoutingA2dpWakeCooldownMs))
                {
                    a.PendingRoutingStart = true;
                    Log.Info("a2dp", $"{link.Address:X12}: routing A2DP start queued behind in-flight AVDTP (label={a.OwnLabel})");
                }
                return;
            }
            if (!a.Streaming || link.PeerA2dpHeld)
            {
                if (a.LastRoutingRestartAt != 0 && now - a.LastRoutingRestartAt < RoutingA2dpWakeCooldownMs)
                {
                    return;
                }
                a.LastRoutingRestartAt = now;
                a.PendingRoutingStart = false;
                a.RoutingStartRetries = 0;
                a.RetryGeneration++;
                Log.Info("a2dp", $"{link.Address:X12}: routing A2DP start (peerHeld={link.PeerA2dpHeld} streaming={a.Streaming}) for SEID {a.Seid}");
                SendOwnAvdtpLocked(link, a, AvdtpStart);
                return;
            }
            if (!forceBounce)
            {
                return;
            }
            if (a.LastRoutingRestartAt != 0 && now - a.LastRoutingRestartAt < RoutingA2dpRestartCooldownMs)
            {
                return;
            }
            a.LastRoutingRestartAt = now;
            Log.Info("a2dp", $"{link.Address:X12}: routing A2DP restart (SUSPEND -> START) for SEID {a.Seid}");
            link.A2dpRestart = true;
            HoldA2dpLocked(link);
        }
    }

    // After their mic stream stops, AirPods can leave one bud silent until the A2DP stream starts again: it is suspended
    // and started again here while Windows plays (not for a call or voice link, which hold the stream themselves).
    private void RestartA2dpAfterMicLocked(Link link)
    {
        if (link.A2dpHeld || link.CallAudio || link.Voice is not null
            || link.Avdtp is not { Streaming: true, WindowsStreaming: true, Seid: > 0, OwnLabel: < 0 })
        {
            return;
        }
        Log.Info("a2dp", $"{link.Address:X12}: the mic stopped: restarting the stream");
        link.A2dpRestart = true;
        HoldA2dpLocked(link);
    }

    private void EndA2dpRestartLocked(Link link)
    {
        if (link.A2dpRestart)
        {
            link.A2dpRestart = false;
            ReleaseA2dpLocked(link);
        }
    }

    // Answers Windows' START or SUSPEND as accepted while the stream is held.
    private void AnswerWindowsLocked(Link link, AvdtpState a, byte label, byte signal)
    {
        string reason = link.A2dpHeld
            ? "stream held for the voice link"
            : signal == AvdtpStart
                ? "peer owns dual-host routing (awaiting AAP Claim)"
                : "stream already suspended by AirPods";
        Log.Info("a2dp", $"{link.Address:X12}: Windows' AVDTP {(signal == AvdtpStart ? "START" : "SUSPEND")} answered here ({reason})");
        var frame = new byte[4 + 4 + 2];
        BinaryPrimitives.WriteUInt16LittleEndian(frame, (ushort)(link.Handle | (0b10 << 12)));
        BinaryPrimitives.WriteUInt16LittleEndian(frame.AsSpan(2), 4 + 2);
        BinaryPrimitives.WriteUInt16LittleEndian(frame.AsSpan(4), 2);
        BinaryPrimitives.WriteUInt16LittleEndian(frame.AsSpan(6), a.SignalLocal);
        frame[8] = (byte)((label << 4) | 0x02);
        frame[9] = signal;
        _aclOut.Add(frame);
        _aclOut.End();
        NotifyAclOutLocked();
    }

    // Windows counts every ACL packet it sends until the controller reports it completed: a dropped one is reported here.
    private void CompleteDroppedLocked(int handle)
    {
        if (!_links.TryGetValue(handle, out Link? link) || !Counted(link))
        {
            return;
        }
        byte[] e = [0x13, 5, 1, (byte)handle, (byte)(handle >> 8), 1, 0];
        _eventsOut.Add(e);
        _eventsOut.End();
        NotifyEventsOutLocked();
    }

    /// <summary>Windows' view and the AirPods' real state of the A2DP stream on one link.</summary>
    internal sealed class AvdtpState
    {
        public ushort SignalLocal;
        public ushort SignalRemote;
        public ushort MediaLocal;
        public ushort MediaRemote;
        /// <summary>ACP SEID of the stream (the AirPods' sink endpoint).</summary>
        public byte Seid;
        /// <summary>The AirPods stream (Windows' START accepted by AirPods, or ours accepted).</summary>
        public bool Streaming;
        /// <summary>Windows believes it streams (its START answered, by the AirPods or here).</summary>
        public bool WindowsStreaming;
        /// <summary>True while a forwarded Windows AVDTP START is awaiting AirPods' Accept/Reject.</summary>
        public bool WindowsStartPending;
        /// <summary>Environment.TickCount64 when the pending Windows AVDTP START was forwarded.</summary>
        public long WindowsStartSentAt;
        public int LastWindowsLabel;
        /// <summary>Transaction label of our command waiting for its answer, -1 when none.</summary>
        public int OwnLabel = -1;
        /// <summary>Our commands sent so far, so a timeout only acts for the command it was started for.</summary>
        public int OwnSent;
        /// <summary>Last routing-triggered A2DP restart tick (ms) for cooldown throttling.</summary>
        public long LastRoutingRestartAt;
        /// <summary>Another routing wake arrived while an AVDTP command was already in flight.</summary>
        public bool PendingRoutingStart;
        /// <summary>Bounded retries for a routing-triggered AVDTP START that timed out or was rejected mid-handoff.</summary>
        public int RoutingStartRetries;
        /// <summary>Invalidates any pending delayed retry task when a new start/suspend/accept supersedes it.</summary>
        public int RetryGeneration;
        /// <summary>Windows A2DP media packets dropped while PeerA2dpHeld was active (for diagnostics).</summary>
        public long PeerDroppedMediaPackets;
    }
}
