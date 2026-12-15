namespace AirPodsBridge.Service;

/// <summary>
/// Pipe contract between the AirPodsBridge service (LocalSystem) and the per-user app. Local only, message mode, ACL'd to
/// SYSTEM, Administrators and interactive users; integers little-endian.
///
/// \\.\pipe\AirPodsBridge.Aap - one connection = one AAP channel (L2CAP PSM 0x1001) to one AirPods.
///   app -> service, first: "AP" + u64 Bluetooth address.
///   service -> app: 0x02 + u32 Win32 error (0 open, 1167 no ACL link, 170 already open, 1225 refused, 121 timeout);
///     the pipe closes after a nonzero reply.
///   Open: app -> service = one AAP packet per message (max 1691 bytes).
///         service -> app = 0x00 + inbound AAP packet; 0x01 + u32 error when the channel ended (1167 link lost,
///         0 closed by the AirPods), then the pipe closes; 0x03 + u8 call audio (Hands-Free) starting or up (1) or
///         ended (0), sent before the call audio link is up, on change and on open.
///   Closing the pipe closes the channel.
///   HD voice (experimental; the service runs Hands-Free with the AirPods itself, see 0x27):
///     app -> service: 0xF1 + u8 (1 start, 0 stop) the voice link; 0xF2 + bytes = downlink voice data in the link's
///       framing, queued and sent at the link's pace; 0xF3 + bytes = one framed silent unit, sent whenever the queue
///       is empty.
///     service -> app: 0x04 + u8 state (0 down, 1 up, 2 failed) + u16 HFP codec ID + u8 interval in
///       slots (0.625 ms) + u16 packet length in + u16 packet length out, on change; 0x05 + bytes = uplink voice data
///       as it came over the air (whole packets, in order).
///
/// \\.\pipe\AirPodsBridge.Mic - the virtual microphone "Headset (A2DP, &lt;AirPods name&gt;)", "Headset (HD, ...)" for HD voice
///   of a model without the stereo mic. One client at a time.
///   app -> service: 0x10 + u64 address + u8 flags + UTF-8 name, on connect and on change. Flag 1 = AirPods' name
///     (else Windows' name, used only while the service has none), flag 2 = HD voice mic. Only that pair's mic is shown;
///     renaming the mic being recorded from waits until recording stops. Address 0 = no mic.
///   app -> service: 0x11 + i64 position of the first sample on the AirPods' clock (48 kHz samples) + PCM,
///     mono 48 kHz s16le, even length, max 65536 bytes.
///   service -> app: 0x12 + u8 capture state (1 = an app records). After connect and on change.
///
/// \\.\pipe\AirPodsBridge.Service - service state.
///   service -> app: 0x20 + u8 state + UTF-8 detail. After connect and on change.
///   app -> service: 0x21 = retry the adapter takeover after the Guard handed it back.
///   app -> service: 0x27 + u64 address + u8 (1 on, 0 off) = HD voice for that pair (kept across restarts). With it on
///     and Windows' Hands-Free off for the pair, the service runs Hands-Free itself instead of declining it.
///   app -> service: 0x28 + u64 address = send HCI_Disconnect (0x0406, reason 0x13) on the classic ACL handle for that
///     device so Windows and the AirPods truly drop the link (even when Intel SST ignores KSPROPERTY_ONESHOT_DISCONNECT).
///   app -> service: 0x29 + u8 (1 on, 0 off) = low-latency A2DP mode (kept across restarts). With it on, the proxy masks
///     AAC in AVDTP GET_(ALL_)CAPABILITIES replies so Windows negotiates low-latency SBC instead of buffered AAC.
///   app -> service: 0x2B + u64 address [+ u8 forceBounce] = restart or wake the A2DP stream while Windows streams
///     (forceBounce=0 wakes a peer-suspended/inactive stream with AVDTP START; forceBounce=1 or omitted also bounces
///     an active stream via AVDTP SUSPEND -> START). Used when reclaiming audio in dual-host mode.
///   app -> service: 0x2C + u64 address + u8 mode = dual-host peer audio ownership hint (1 = peer currently owns
///     routing so Windows' raw AVDTP START is held locally until AAP Claim + RestartA2dp; 2 = PC now owns routing,
///     stop holding future Windows STARTs without auto-starting; 0 = disabled, stop holding and release any held stream).
///   (No online update channel: this bridge is pure local use and makes no network requests.)
/// </summary>
internal static class Protocol
{
    public const string AapPipe = "AirPodsBridge.Aap";
    public const string MicPipe = "AirPodsBridge.Mic";
    public const string StatusPipe = "AirPodsBridge.Service";

    public const byte AapData = 0x00;
    public const byte AapEnded = 0x01;
    public const byte AapOpenResult = 0x02;
    public const byte AapCallAudio = 0x03;
    public const byte VoiceState = 0x04;
    public const byte VoiceData = 0x05;
    public const byte VoiceControl = 0xF1;
    public const byte VoiceDownlink = 0xF2;
    public const byte VoiceSilence = 0xF3;
    public const byte MicDevice = 0x10;
    public const byte MicNameReported = 1;
    public const byte MicHdVoice = 2;
    public const byte MicPcm = 0x11;
    public const byte MicCapture = 0x12;
    public const byte Status = 0x20;
    public const byte Retry = 0x21;
    public const byte SetHdVoice = 0x27;
    public const byte DisconnectAcl = 0x28;
    public const byte SetLowLatency = 0x29;
    // 0x2A + u64 LE address + u8 enabled. Valid only for this status pipe's lifetime.
    public const byte SetSharedRouting = 0x2A;
    // 0x2B + u64 LE address [+ u8 forceBounce]. Wake a peer-suspended stream or bounce A2DP.
    public const byte RestartA2dp = 0x2B;
    // 0x2C + u64 LE address + u8 mode (0=off+release, 1=hold Windows START for peer, 2=off without auto-start).
    public const byte SetPeerAudioHold = 0x2C;

    public const int MaxAapPacket = 1691;
    public const int MaxPcm = 65536;

    public const int ErrorTimeout = 121;
    public const int ErrorBusy = 170;
    public const int ErrorNotConnected = 1167;
    public const int ErrorRefused = 1225;
}

/// <summary>Values of the 0x20 status message.</summary>
internal enum ServiceState : byte
{
    /// <summary>Taking over the adapter.</summary>
    Starting = 0,
    /// <summary>The adapter runs through AirPodsBridge; all features available.</summary>
    Running = 1,
    /// <summary>The Guard gave the adapter back to Windows' own driver after repeated failures (error B2).</summary>
    Native = 2,
    /// <summary>
    /// No adapter to take over. Detail: "not-usb" = only non-USB adapters (UART, SDIO; error B3), "none" = no adapter,
    /// "usbip-missing" = usbip-win2 not installed.
    /// </summary>
    Unsupported = 3,
}
