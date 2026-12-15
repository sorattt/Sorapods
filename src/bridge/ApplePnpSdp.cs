using System.Runtime.InteropServices;

namespace AirPodsBridge.Service;

/// <summary>
/// Publishes the temporary Apple PnP Information (DID 1.3, vendor 0x004C) SDP record on the local
/// Bluetooth radio while shared routing is persisted and no daemon client has taken ownership yet.
/// Prevents Windows from auto-connecting AirPods during boot or service restart before sorapodsd
/// launches, which otherwise causes AirPods to cache Windows as a non-Apple single-host peer.
/// </summary>
internal sealed class ApplePnpSdp : IDisposable
{
    private const uint BthSdpVersion = 1;
    private const uint NsBth = 16;
    private const int RnrServiceRegister = 0;
    private const int RnrServiceDelete = 2;

    // Identical 45-byte SDP Data Element sequence to src/daemon/src/routing_sdp.rs.
    private static readonly byte[] Record =
    [
        0x35, 43, 0x09, 0, 1, 0x35, 3, 0x19, 0x12, 0, // PnP Information (0x1200)
        0x09, 2, 0, 0x09, 1, 3, // DID 1.3
        0x09, 2, 1, 0x09, 0, 0x4c, // Apple Inc. (Bluetooth SIG vendor 0x004C)
        0x09, 2, 2, 0x09, 0, 0, 0x09, 2, 3, 0x09, 0, 0, 0x09, 2, 4, 0x28, 1, // primary
        0x09, 2, 5, 0x09, 0, 1, // vendor ID source = Bluetooth SIG
    ];

    private readonly Lock _lock = new();
    private nint _handle;
    private bool _wsaStarted;
    private bool _disposed;

    public bool IsRegistered
    {
        get
        {
            lock (_lock)
            {
                return _handle != 0;
            }
        }
    }

    public bool TryRegister(string why, out int wsaError)
    {
        lock (_lock)
        {
            wsaError = 0;
            if (_disposed)
            {
                return false;
            }
            if (_handle != 0)
            {
                return true;
            }
            if (!EnsureWsaLocked(out wsaError))
            {
                return false;
            }
            nint handle = 0;
            if (!Publish(RnrServiceRegister, ref handle, out wsaError))
            {
                return false;
            }
            _handle = handle;
            Log.Info("sdp", $"bootstrap Apple PnP SDP record registered ({why}, handle=0x{_handle:X})");
            return true;
        }
    }

    public void Unregister(string why, bool silentOnError = false)
    {
        lock (_lock)
        {
            if (_handle == 0)
            {
                return;
            }
            nint handle = _handle;
            _handle = 0;
            if (Publish(RnrServiceDelete, ref handle, out int err))
            {
                Log.Info("sdp", $"bootstrap Apple PnP SDP record removed ({why})");
            }
            else if (!silentOnError)
            {
                Log.Info("sdp", $"bootstrap Apple PnP SDP record removal ({why}): WSA error {err}");
            }
        }
    }

    public void Dispose()
    {
        lock (_lock)
        {
            if (_disposed)
            {
                return;
            }
            _disposed = true;
            if (_handle != 0)
            {
                nint handle = _handle;
                _handle = 0;
                Publish(RnrServiceDelete, ref handle, out _);
            }
            if (_wsaStarted)
            {
                _wsaStarted = false;
                _ = WSACleanup();
            }
        }
    }

    private unsafe bool EnsureWsaLocked(out int wsaError)
    {
        if (_wsaStarted)
        {
            wsaError = 0;
            return true;
        }
        // WSADATA is 408 bytes on x64; 512 gives clean headroom.
        byte* data = stackalloc byte[512];
        int rc = WSAStartup(0x0202, data);
        if (rc != 0)
        {
            wsaError = rc;
            return false;
        }
        _wsaStarted = true;
        wsaError = 0;
        return true;
    }

    private static unsafe bool Publish(int op, ref nint recordHandle, out int wsaError)
    {
        // BTH_SET_SERVICE layout on x64 (44-byte header + inline pRecord):
        //   0: PULONG  pSdpVersion    (8)
        //   8: HANDLE* pRecordHandle  (8)
        //  16: ULONG   fCodService    (4)
        //  20: ULONG   Reserved[5]   (20)
        //  40: ULONG   ulRecordLength (4)
        //  44: UCHAR   pRecord[N]
        const int headerSize = 44;
        int totalSize = headerSize + Record.Length;
        byte* buffer = stackalloc byte[totalSize];
        new Span<byte>(buffer, totalSize).Clear();

        uint version = BthSdpVersion;
        nint id = recordHandle;
        *(nint*)(buffer + 0) = (nint)(&version);
        *(nint*)(buffer + 8) = (nint)(&id);
        *(uint*)(buffer + 40) = (uint)Record.Length;
        Record.AsSpan().CopyTo(new Span<byte>(buffer + headerSize, Record.Length));

        var blob = new Blob
        {
            CbSize = (uint)totalSize,
            PBlobData = (nint)buffer,
        };

        var query = new WsaQuerySetW
        {
            DwSize = (uint)sizeof(WsaQuerySetW),
            DwNameSpace = NsBth,
            LpBlob = (nint)(&blob),
        };

        if (WSASetServiceW(ref query, op, 0) != 0)
        {
            wsaError = WSAGetLastError();
            return false;
        }
        recordHandle = id;
        wsaError = 0;
        return true;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct Blob
    {
        public uint CbSize;
        public nint PBlobData;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct WsaQuerySetW
    {
        public uint DwSize;
        public nint LpszServiceInstanceName;
        public nint LpServiceClassId;
        public nint LpVersion;
        public nint LpszComment;
        public uint DwNameSpace;
        public nint LpNSProviderId;
        public nint LpszContext;
        public uint DwNumberOfProtocols;
        public nint LpafpProtocols;
        public nint LpszQueryString;
        public uint DwNumberOfCsAddrs;
        public nint LpcsaBuffer;
        public uint DwOutputFlags;
        public nint LpBlob;
    }

    [DllImport("ws2_32.dll", ExactSpelling = true)]
    private static extern unsafe int WSAStartup(ushort versionRequested, byte* wsaData);

    [DllImport("ws2_32.dll", ExactSpelling = true)]
    private static extern int WSACleanup();

    [DllImport("ws2_32.dll", ExactSpelling = true)]
    private static extern int WSASetServiceW(ref WsaQuerySetW lpqsRegInfo, int essOperation, uint dwControlFlags);

    [DllImport("ws2_32.dll", ExactSpelling = true)]
    private static extern int WSAGetLastError();
}
