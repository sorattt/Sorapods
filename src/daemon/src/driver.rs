//! Named-pipe transport to **AirPodsBridge.Service** — replaces the old
//! SorapodsAAP kernel-driver bridge entirely.
//!
//! Every kernel-mode call (`SetupDi*`, `GUID_DEVINTERFACE_SORAPODSAAP`,
//! `DeviceIoControl`) is gone. The AAP L2CAP channel (PSM 0x1001) is owned by the
//! user-mode `AirPodsBridge.Service`, and we drive it through two message-mode
//! named pipes:
//!
//! * `\\.\pipe\AirPodsBridge.Aap`     — the raw AAP byte stream
//! * `\\.\pipe\AirPodsBridge.Service` — bridge state notifications + retry
//!
//! ## Aap pipe framing
//!
//! Client → service:
//!   * connect: 10 bytes `["A","P"] + addr.to_le_bytes()` (addr is the 48-bit BT
//!     address, little-endian, zero-extended to u64);
//!   * afterwards: each raw AAP message, at most [`MAX_AAP_MESSAGE`] bytes.
//!
//! Service → client (first packet after connect is the ack):
//!   * `0x02 + u32 LE err`  — connect ack; `err == 0` means PSM 0x1001 is up;
//!   * `0x00 + payload`     — one inbound AAP message (queued to `recv`);
//!   * `0x01 + u32 LE err`  — channel dropped (`status()` → 0), read thread exits;
//!   * `0x03 + u8 call_audio` — call-audio flag changed.
//!
//! The pipe is opened with `FILE_FLAG_OVERLAPPED` and `PIPE_READMODE_MESSAGE`, and
//! read/write use OVERLAPPED I/O. A synchronous handle would serialize the two
//! directions, so a blocking `ReadFile` in the reader thread would stall every
//! `WriteFile`; OVERLAPPED keeps them concurrent.

use std::io;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{CreateFileW, ReadFile, WriteFile};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Pipes::SetNamedPipeHandleState;
use windows_sys::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};

pub const AAP_PIPE: &str = r"\\.\pipe\AirPodsBridge.Aap";
pub const SERVICE_PIPE: &str = r"\\.\pipe\AirPodsBridge.Service";

/// Hard ceiling on one raw AAP message (the L2CAP MTU the bridge guarantees).
pub const MAX_AAP_MESSAGE: usize = 1691;

/// Local sentinel used when the Service pipe is not connected / has just dropped.
/// It is deliberately outside the `ServiceState` range (0..=3), so
/// [`bridge_state_name`] maps it to `"offline"`.
pub const BRIDGE_OFFLINE: u8 = 0xFF;

const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const OPEN_EXISTING: u32 = 3;
const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;
const PIPE_READMODE_MESSAGE: u32 = 0x0000_0002;

const WAIT_OBJECT_0: u32 = 0;
const INFINITE: u32 = u32::MAX;
const ERROR_IO_PENDING: u32 = 997;
const ERROR_MORE_DATA: u32 = 234;

/// A read/write wait for a single handshake/short operation.
const IO_TIMEOUT_MS: u32 = 5_000;

/// Connect-handshake wait for the `0x02` ack. Generous (10 s): the bridge may
/// still be bringing the L2CAP (PSM 0x1001) channel up over Bluetooth, which can
/// take several seconds on a cold link — 5 s was too tight and misreported a
/// slow-but-healthy connect as a timeout.
const CONNECT_TIMEOUT_MS: u32 = 10_000;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

// ---- pure protocol helpers (unit-tested below) -----------------------------

/// Build the 10-byte Aap-pipe handshake: `b"AP"` followed by `addr` in LE.
pub fn encode_handshake(addr: u64) -> [u8; 10] {
    let mut b = [0u8; 10];
    b[0] = b'A';
    b[1] = b'P';
    b[2..10].copy_from_slice(&addr.to_le_bytes());
    b
}

/// Parse the connect ack `0x02 + u32 LE err`. Returns `Some(err)` if this is a
/// valid ack packet, `None` otherwise.
pub fn parse_connect_ack(buf: &[u8]) -> Option<u32> {
    if buf.len() >= 5 && buf[0] == 0x02 {
        Some(u32::from_le_bytes([buf[1], buf[2], buf[3], buf[4]]))
    } else {
        None
    }
}

/// One inbound Aap-pipe frame, decoded by its opcode byte.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    /// `0x00` — an inbound AAP message.
    Data(Vec<u8>),
    /// `0x01` — the channel dropped; carries the u32 error code.
    Disconnected(u32),
    /// `0x03` — call-audio flag.
    CallAudio(bool),
    /// Anything we don't recognise.
    Unknown,
}

/// Decode one inbound Aap-pipe frame.
pub fn parse_aap_frame(buf: &[u8]) -> Frame {
    match buf.first().copied() {
        Some(0x00) => Frame::Data(buf[1..].to_vec()),
        Some(0x01) => {
            let err = if buf.len() >= 5 {
                u32::from_le_bytes([buf[1], buf[2], buf[3], buf[4]])
            } else {
                0
            };
            Frame::Disconnected(err)
        }
        Some(0x03) => Frame::CallAudio(buf.get(1).copied().unwrap_or(0) != 0),
        _ => Frame::Unknown,
    }
}

/// Parse a Service-pipe state notification `0x20 + u8 state + UTF-8 detail`.
pub fn parse_service_state(buf: &[u8]) -> Option<(u8, String)> {
    if buf.len() >= 2 && buf[0] == 0x20 {
        Some((
            buf[1],
            String::from_utf8_lossy(&buf[2..]).into_owned(),
        ))
    } else {
        None
    }
}

/// Human-readable name for the bridge state byte carried by `0x20` messages.
///
/// The values mirror [`ServiceState` in `src/bridge/Protocol.cs`], which is
/// **0-based**: `0 = Starting`, `1 = Running`, `2 = Native`, `3 = Unsupported`.
/// Anything else — notably the local [`BRIDGE_OFFLINE`] sentinel — is `"offline"`.
pub fn bridge_state_name(state: u8) -> &'static str {
    match state {
        0 => "starting",
        1 => "running",
        2 => "native_guard",
        3 => "unsupported",
        _ => "offline",
    }
}

// ---- OVERLAPPED I/O helpers ------------------------------------------------

/// Owns a pipe `HANDLE` and closes it **exactly once**, when the last `Arc` drops.
///
/// Both the send path (`DriverInner` / `BridgeService`) and the read loop hold an
/// `Arc<OwnedPipe>`. A shutdown path only cancels pending I/O and drops its own
/// clone; the read loop, woken by `CancelIoEx`, exits and drops the final `Arc`,
/// whose `Drop` performs the sole `CloseHandle`. This removes the use-after-close
/// window a manual early `CloseHandle` left open while the reader was still
/// blocked in an OVERLAPPED `ReadFile`.
struct OwnedPipe(HANDLE);

impl Drop for OwnedPipe {
    fn drop(&mut self) {
        unsafe {
            CancelIoEx(self.0, ptr::null());
            CloseHandle(self.0);
        }
    }
}
// HANDLE is a raw pointer; we move it across threads deliberately (the handle is
// valid process-wide, and every field that touches it is behind a Mutex / used by
// exactly one owner thread).
unsafe impl Send for OwnedPipe {}
unsafe impl Sync for OwnedPipe {}

/// One OVERLAPPED read. `timeout` is in ms (`INFINITE` to block forever).
///
/// Win32 rules for a `FILE_FLAG_OVERLAPPED` handle, which the previous code
/// violated in two ways that silently broke the reader:
///
/// * `lpNumberOfBytesRead` must be `NULL` — when `ReadFile` completes
///   **synchronously** (returns TRUE) on an overlapped handle the OS is not
///   required to fill it, so reading it back as `got` returned 0 and the read
///   loop treated a healthy pipe as closed.
/// * the event must be reset (or auto-reset, `bManualReset = 0`) before every
///   operation. A reused manual-reset event stays signaled after the first
///   completion, so `WaitForSingleObject` returned immediately on the next read
///   and `GetOverlappedResult(..., 0)` failed with `ERROR_IO_INCOMPLETE`.
///
/// So the byte count always comes from `GetOverlappedResult(h, &ov, &mut n, 1)`
/// — on the synchronous-success path **and** after an async wait.
unsafe fn ov_read(h: HANDLE, event: HANDLE, buf: &mut [u8], timeout: u32) -> io::Result<usize> {
    let mut ov: OVERLAPPED = std::mem::zeroed();
    ov.hEvent = event;
    // Clear any signal left over from a previous operation sharing this event.
    ResetEvent(event);
    let ok = ReadFile(h, buf.as_mut_ptr(), buf.len() as u32, ptr::null_mut(), &mut ov);
    if ok != 0 {
        // Synchronous completion: fetch the real count via GetOverlappedResult
        // (never `lpNumberOfBytesRead`, which may be unset here).
        let mut n: u32 = 0;
        if GetOverlappedResult(h, &ov, &mut n, 1) != 0 {
            return Ok(n as usize);
        }
        return Err(io::Error::last_os_error());
    }
    let e = GetLastError();
    if e == ERROR_IO_PENDING {
        let w = WaitForSingleObject(event, timeout);
        if w != WAIT_OBJECT_0 {
            CancelIoEx(h, &ov);
            return Err(io::Error::new(io::ErrorKind::TimedOut, "pipe read timeout"));
        }
        let mut n: u32 = 0;
        if GetOverlappedResult(h, &ov, &mut n, 1) != 0 {
            return Ok(n as usize);
        }
        let e2 = GetLastError();
        if e2 == ERROR_MORE_DATA {
            return Ok(n as usize);
        }
        return Err(io::Error::from_raw_os_error(e2 as i32));
    }
    if e == ERROR_MORE_DATA {
        // The message fit got truncated: the bytes that fit are still readable.
        let mut n: u32 = 0;
        let _ = GetOverlappedResult(h, &ov, &mut n, 1);
        return Ok(n as usize);
    }
    Err(io::Error::from_raw_os_error(e as i32))
}

/// One OVERLAPPED write — a single pipe message. Returns the number of bytes the
/// OS reports written, obtained the same way as [`ov_read`] (NULL
/// `lpNumberOfBytesWritten`, then `GetOverlappedResult(..., 1)`).
unsafe fn ov_write(h: HANDLE, event: HANDLE, data: &[u8], timeout: u32) -> io::Result<usize> {
    let mut ov: OVERLAPPED = std::mem::zeroed();
    ov.hEvent = event;
    ResetEvent(event);
    let ok = WriteFile(h, data.as_ptr(), data.len() as u32, ptr::null_mut(), &mut ov);
    if ok != 0 {
        let mut n: u32 = 0;
        if GetOverlappedResult(h, &ov, &mut n, 1) != 0 {
            return Ok(n as usize);
        }
        // Synchronous success but GOR failed to report: assume the whole write.
        return Ok(data.len());
    }
    let e = GetLastError();
    if e == ERROR_IO_PENDING {
        let w = WaitForSingleObject(event, timeout);
        if w != WAIT_OBJECT_0 {
            CancelIoEx(h, &ov);
            return Err(io::Error::new(io::ErrorKind::TimedOut, "pipe write timeout"));
        }
        let mut n: u32 = 0;
        if GetOverlappedResult(h, &ov, &mut n, 1) != 0 {
            return Ok(n as usize);
        }
        return Err(io::Error::last_os_error());
    }
    Err(io::Error::from_raw_os_error(e as i32))
}

/// Dedicated read loop over the Aap pipe. Runs until the channel drops (`0x01`),
/// the pipe closes, or an I/O error occurs, then leaves `status` at 0.
///
/// It logs the first [`FRAME_LOG_LIMIT`] frames (opcode, length, first 16 bytes)
/// and the reason it exited, so a "no packets" report can be told apart from a
/// pipe that delivers frames the higher layer drops: if frames appear here but
/// the app still sees nothing, the fault is above the transport; if not even the
/// first frame appears, the pipe/channel never carried data.
fn read_loop(handle: Arc<OwnedPipe>, tx: Sender<Vec<u8>>, status: Arc<AtomicU32>, call_audio: Arc<AtomicBool>) {
    const FRAME_LOG_LIMIT: u64 = 15;
    let mut buf = vec![0u8; MAX_AAP_MESSAGE + 8];
    // Auto-reset event: bManualReset = 0 so each completed wait re-arms it.
    let event = unsafe { CreateEventW(ptr::null(), 0, 0, ptr::null()) };
    if event.is_null() {
        crate::log("driver/read_loop: CreateEventW failed — read loop not started");
        status.store(0, Ordering::SeqCst);
        return;
    }
    let mut frames: u64 = 0;
    loop {
        let n = match unsafe { ov_read(handle.0, event, &mut buf, INFINITE) } {
            Ok(0) => {
                crate::log("driver/read_loop: ov_read returned 0 bytes (pipe closed) — exiting");
                break;
            }
            Ok(n) => n,
            Err(e) => {
                crate::log(&format!(
                    "driver/read_loop: ov_read failed — {e} (kind={:?}); exiting",
                    e.kind()
                ));
                break;
            }
        };
        frames += 1;
        if frames <= FRAME_LOG_LIMIT {
            let kind = buf[0];
            let kind_name = match kind {
                0x00 => "data",
                0x01 => "disconnected",
                0x03 => "call_audio",
                _ => "unknown",
            };
            let hex: String = buf[..n.min(16)]
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<Vec<_>>()
                .join(" ");
            crate::log(&format!(
                "driver/read_loop: frame #{frames} type=0x{kind:02x}({kind_name}) len={n} first16={hex}"
            ));
        }
        match parse_aap_frame(&buf[..n]) {
            Frame::Data(payload) => {
                if tx.send(payload).is_err() {
                    crate::log("driver/read_loop: recv channel closed — exiting");
                    break;
                }
            }
            Frame::Disconnected(err) => {
                crate::log(&format!(
                    "driver/read_loop: channel dropped by bridge (err={err}) — exiting"
                ));
                status.store(0, Ordering::SeqCst);
                break;
            }
            Frame::CallAudio(on) => {
                call_audio.store(on, Ordering::SeqCst);
            }
            Frame::Unknown => {
                if frames <= FRAME_LOG_LIMIT {
                    crate::log("driver/read_loop: unknown frame opcode — ignored");
                }
            }
        }
    }
    crate::log(&format!("driver/read_loop: exit after {frames} frame(s)"));
    status.store(0, Ordering::SeqCst);
    unsafe { CloseHandle(event) };
}

// ---- Driver ----------------------------------------------------------------

struct DriverInner {
    /// Aap-pipe handle, shared with the read loop. `None` until `connect()`
    /// succeeds, then `None` again after `close_now()` / drop. The read loop holds
    /// its own `Arc` clone, so dropping ours never closes the handle underneath it.
    handle: Mutex<Option<Arc<OwnedPipe>>>,
    /// Serializes writes (one AAP message per WriteFile).
    write_lock: Mutex<()>,
    /// Inbound AAP messages, fed by `read_loop`, drained by `recv`.
    rx: Mutex<Option<Receiver<Vec<u8>>>>,
    /// 2 = channel active, 0 = dropped.
    status: Arc<AtomicU32>,
    /// Call-audio flag reported by the bridge (`0x03`).
    call_audio: Arc<AtomicBool>,
}

impl Drop for DriverInner {
    fn drop(&mut self) {
        if let Some(h) = self.handle.lock().unwrap().take() {
            // Only cancel. The read loop — woken by this — exits and drops the
            // final `Arc`, whose `OwnedPipe::drop` does the one `CloseHandle`.
            unsafe {
                CancelIoEx(h.0, ptr::null());
            }
        }
    }
}

/// Cloneable, thread-safe AAP transport shared by the receive loop and the
/// command/ANC senders.
#[derive(Clone)]
pub struct Driver {
    inner: Arc<DriverInner>,
}

impl Driver {
    /// Initialise the client handle structure. The service is not required to be
    /// up yet and no device node is pre-bound — the real pipe is opened in
    /// `connect()`, so a bridge that starts a moment later is fine.
    pub fn open() -> io::Result<Driver> {
        Ok(Driver {
            inner: Arc::new(DriverInner {
                handle: Mutex::new(None),
                write_lock: Mutex::new(()),
                rx: Mutex::new(None),
                status: Arc::new(AtomicU32::new(0)),
                call_audio: Arc::new(AtomicBool::new(false)),
            }),
        })
    }

    /// Open `\\.\pipe\AirPodsBridge.Aap`, switch it to message read mode, send the
    /// 10-byte handshake and read the `0x02` ack. On `err == 0` the PSM 0x1001
    /// channel is up: store the handle, arm the `recv` channel and spawn the reader.
    pub fn connect(&self, addr: u64, _psm: u16) -> io::Result<bool> {
        let path = wide(AAP_PIPE);
        let h = unsafe {
            CreateFileW(
                path.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                ptr::null_mut(),
            )
        };
        if h == INVALID_HANDLE_VALUE || h.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mode: u32 = PIPE_READMODE_MESSAGE;
        if unsafe { SetNamedPipeHandleState(h, &mode, ptr::null(), ptr::null()) } == 0 {
            unsafe { CloseHandle(h) };
            return Err(io::Error::last_os_error());
        }
        let event = unsafe { CreateEventW(ptr::null(), 0, 0, ptr::null()) };
        if event.is_null() {
            unsafe { CloseHandle(h) };
            return Err(io::Error::last_os_error());
        }

        let handshake = encode_handshake(addr);
        let ack = (|| -> io::Result<u32> {
            let written = unsafe { ov_write(h, event, &handshake, CONNECT_TIMEOUT_MS)? };
            let mut buf = [0u8; 64];
            let n = unsafe { ov_read(h, event, &mut buf, CONNECT_TIMEOUT_MS)? };
            parse_connect_ack(&buf[..n]).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("bad connect ack (n={n}, first={:02x?})", &buf[..n.min(8)]),
                )
            })
            .map(|err| {
                static NO_LINK_STREAK: AtomicU32 = AtomicU32::new(0);
                if err == 1167 {
                    let count = NO_LINK_STREAK.fetch_add(1, Ordering::Relaxed) + 1;
                    if count == 1 || count % 15 == 0 {
                        crate::log(&format!(
                            "driver/connect: waiting for ACL link (err=1167, attempt #{count})"
                        ));
                    }
                } else {
                    NO_LINK_STREAK.store(0, Ordering::Relaxed);
                    crate::log(&format!(
                        "driver/connect: handshake wrote {written}/{} bytes, ack err={err}",
                        handshake.len()
                    ));
                }
                err
            })
        })();

        let err = match ack {
            Ok(err) => err,
            Err(e) => {
                crate::log(&format!("driver/connect: handshake write/ack FAILED — {e}"));
                unsafe {
                    CloseHandle(event);
                    CloseHandle(h);
                }
                return Err(e);
            }
        };
        if err != 0 {
            if err != 1167 {
                crate::log(&format!("driver/connect: bridge refused channel, err={err}"));
            }
            unsafe {
                CloseHandle(event);
                CloseHandle(h);
            }
            return Ok(false);
        }

        // Channel is up: wire the handle, channel and reader thread.
        let (tx, rx) = mpsc::channel::<Vec<u8>>();
        *self.inner.rx.lock().unwrap() = Some(rx);
        // One shared owner: we keep a clone, the read loop keeps the other. The
        // handle is closed only when both are gone (see `OwnedPipe::drop`).
        let pipe = Arc::new(OwnedPipe(h));
        *self.inner.handle.lock().unwrap() = Some(pipe.clone());
        self.inner.status.store(2, Ordering::SeqCst);
        self.inner.call_audio.store(false, Ordering::SeqCst);
        unsafe { CloseHandle(event) };

        let status = self.inner.status.clone();
        let call_audio = self.inner.call_audio.clone();
        thread::spawn(move || read_loop(pipe, tx, status, call_audio));
        Ok(true)
    }

    /// Send one raw AAP message (≤ 1691 bytes) over the pipe. Writes are serialized
    /// so concurrent callers never interleave bytes inside a message. Returns the
    /// number of bytes the OS reported written (so callers can log send results
    /// instead of swallowing them).
    pub fn send(&self, data: &[u8]) -> io::Result<usize> {
        if data.len() > MAX_AAP_MESSAGE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "AAP message exceeds 1691 bytes",
            ));
        }
        let _guard = self.inner.write_lock.lock().unwrap();
        let handle = self.inner.handle.lock().unwrap().clone();
        let Some(h) = handle else {
            let e = io::Error::new(io::ErrorKind::NotConnected, "bridge pipe closed");
            crate::log(&format!("driver/send: {e} ({} bytes dropped)", data.len()));
            return Err(e);
        };
        let event = unsafe { CreateEventW(ptr::null(), 0, 0, ptr::null()) };
        if event.is_null() {
            let e = io::Error::last_os_error();
            crate::log(&format!("driver/send: CreateEventW failed — {e}"));
            return Err(e);
        }
        let r = unsafe { ov_write(h.0, event, data, IO_TIMEOUT_MS) };
        unsafe { CloseHandle(event) };
        if let Err(ref e) = r {
            crate::log(&format!(
                "driver/send: ov_write failed ({} bytes, first={:02x?}) — {e}",
                data.len(),
                &data[..data.len().min(8)]
            ));
        }
        r
    }

    /// Block up to `timeout_ms` for one inbound AAP message. Zero busy-polling: the
    /// reader thread pushes into the channel, so `recv_timeout` wakes the instant a
    /// packet lands. Returns `Ok(0)` on timeout or a dropped channel.
    pub fn recv(&self, timeout_ms: u32, buf: &mut [u8]) -> io::Result<usize> {
        let mut guard = self.inner.rx.lock().unwrap();
        let Some(rx) = guard.as_mut() else {
            return Ok(0);
        };
        match rx.recv_timeout(Duration::from_millis(timeout_ms as u64)) {
            Ok(data) => {
                let n = data.len().min(buf.len());
                buf[..n].copy_from_slice(&data[..n]);
                Ok(n)
            }
            // Timeout or the reader dropped its Sender (channel broke) — either way
            // there is nothing to hand back.
            Err(_) => Ok(0),
        }
    }

    /// `Ok(2)` while the channel is active, `Ok(0)` once it has dropped.
    pub fn status(&self) -> io::Result<u32> {
        Ok(self.inner.status.load(Ordering::SeqCst))
    }

    /// Close the Aap-pipe handle immediately so the bridge tears the L2CAP channel
    /// down cleanly (graceful shutdown skips destructors via `process::exit`).
    pub fn close_now(&self) {
        if let Some(h) = self.inner.handle.lock().unwrap().take() {
            // Only cancel: `read_loop` is woken, exits and drops the last `Arc`,
            // whose `OwnedPipe::drop` closes the handle once, safely.
            unsafe {
                CancelIoEx(h.0, ptr::null());
            }
        }
        self.inner.status.store(0, Ordering::SeqCst);
    }

    // ---- ATT (PSM 0x001F) — safe no-op stubs -------------------------------
    //
    // The AirPods Pro 1 (H1) does not expose the Pro-3 hearing-aid GATT surface,
    // and the ATT channel no longer exists (there is no kernel driver to open it).
    // Keep the API so the hearing-aid / GATT-probe modules compile, but make every
    // call a side-effect-free no-op that never spams the log or errors.

    pub fn att_send(&self, _data: &[u8]) -> io::Result<()> {
        Ok(())
    }

    pub fn att_recv(&self, _timeout_ms: u32, _buf: &mut [u8]) -> io::Result<usize> {
        Ok(0)
    }

    pub fn att_diag(&self) -> io::Result<(i32, u32, u32, i32, u32)> {
        Ok((0, 0, 0, 0, 0))
    }
}

// ---- BridgeService state listener -----------------------------------------

/// Lightweight client for `\\.\pipe\AirPodsBridge.Service`. A supervisor thread
/// connects (retrying while the bridge is down), parses `0x20` state messages and
/// forwards them to `on_state`; `retry()` writes a single `0x21` byte to nudge the
/// bridge into re-establishing its native/AAP link.
pub struct BridgeService {
    handle: Arc<Mutex<Option<Arc<OwnedPipe>>>>,
}

impl BridgeService {
    pub fn start(on_state: impl Fn(u8, String) + Send + 'static) -> BridgeService {
        let handle = Arc::new(Mutex::new(None));
        let shared = handle.clone();
        thread::spawn(move || service_supervisor(shared, on_state));
        BridgeService { handle }
    }

    /// Ask the bridge to retry. Best-effort: a no-op while disconnected.
    pub fn retry(&self) {
        self.write_msg(&[0x21u8]);
    }

    /// Ask `AirPodsBridgeService` to issue a real HCI_Disconnect (`0x0406`, reason `0x13`)
    /// for `mac`'s classic Bluetooth ACL handle (`0x28 + u64 LE`). Returns `true` if the
    /// message was written to `\\.\pipe\AirPodsBridge.Service`.
    pub fn disconnect_acl(&self, mac: u64) -> bool {
        let msg = encode_disconnect_acl(mac);
        self.write_msg(&msg)
    }

    /// Enable/disable low-latency A2DP mode (`0x29 + u8`) in `AirPodsBridgeService`.
    /// When enabled, the bridge masks AAC in AVDTP capability replies so Windows
    /// negotiates lower-latency SBC instead of buffered AAC.
    pub fn set_low_latency(&self, enabled: bool) -> bool {
        let msg = encode_set_low_latency(enabled);
        self.write_msg(&msg)
    }

    pub fn set_shared_routing(&self, mac: u64, enabled: bool) -> bool {
        self.write_msg(&encode_shared_routing(mac, enabled))
    }

    /// Ask `AirPodsBridgeService` to wake a peer-suspended/inactive A2DP stream
    /// (`force_bounce = false`, AVDTP START only) or fully bounce an active stream
    /// (`force_bounce = true`, AVDTP SUSPEND -> START) via `0x2B + u64 LE + u8`.
    pub fn restart_a2dp(&self, mac: u64, force_bounce: bool) -> bool {
        self.write_msg(&encode_restart_a2dp(mac, force_bounce))
    }

    /// Inform `AirPodsBridgeService` whether the confirmed dual-host peer currently
    /// owns routing (`0x2C + u64 LE + u8 mode`: 1 = hold raw Windows AVDTP START
    /// for AAP Claim; 2 = PC owns, stop holding without auto-starting; 0 = off and
    /// release any held stream).
    pub fn set_peer_audio_hold(&self, mac: u64, mode: u8) -> bool {
        self.write_msg(&encode_peer_audio_hold(mac, mode))
    }

    fn write_msg(&self, msg: &[u8]) -> bool {
        let handle = self.handle.lock().unwrap().clone();
        let Some(h) = handle else {
            return false;
        };
        let event = unsafe { CreateEventW(ptr::null(), 0, 0, ptr::null()) };
        if event.is_null() {
            return false;
        }
        let ok = unsafe { ov_write(h.0, event, msg, IO_TIMEOUT_MS).is_ok() };
        unsafe { CloseHandle(event) };
        ok
    }

    /// Close the service pipe (used on shutdown). Only cancels: the supervisor's
    /// read loop is woken, exits and drops the last `Arc`, whose `OwnedPipe::drop`
    /// performs the one `CloseHandle`.
    pub fn close(&self) {
        if let Some(h) = self.handle.lock().unwrap().take() {
            unsafe {
                CancelIoEx(h.0, ptr::null());
            }
        }
    }
}

/// Wire encoding of `Protocol.DisconnectAcl` (`0x28 + u64 LE`) on `AirPodsBridge.Service`.
pub(crate) fn encode_disconnect_acl(mac: u64) -> [u8; 9] {
    let mut msg = [0u8; 9];
    msg[0] = 0x28;
    msg[1..9].copy_from_slice(&mac.to_le_bytes());
    msg
}

/// Wire encoding of `Protocol.SetLowLatency` (`0x29 + u8`) on `AirPodsBridge.Service`.
pub(crate) fn encode_set_low_latency(enabled: bool) -> [u8; 2] {
    [0x29, if enabled { 1 } else { 0 }]
}

fn encode_shared_routing(mac: u64, enabled: bool) -> [u8; 10] {
    let mut out = [0; 10];
    out[0] = 0x2a;
    out[1..9].copy_from_slice(&mac.to_le_bytes());
    out[9] = enabled as u8;
    out
}

/// Wire encoding of `Protocol.RestartA2dp` (`0x2B + u64 LE + u8 forceBounce`) on `AirPodsBridge.Service`.
pub(crate) fn encode_restart_a2dp(mac: u64, force_bounce: bool) -> [u8; 10] {
    let mut msg = [0u8; 10];
    msg[0] = 0x2b;
    msg[1..9].copy_from_slice(&mac.to_le_bytes());
    msg[9] = force_bounce as u8;
    msg
}

/// Wire encoding of `Protocol.SetPeerAudioHold` (`0x2C + u64 LE + u8 mode`) on `AirPodsBridge.Service`.
pub(crate) fn encode_peer_audio_hold(mac: u64, mode: u8) -> [u8; 10] {
    let mut msg = [0u8; 10];
    msg[0] = 0x2c;
    msg[1..9].copy_from_slice(&mac.to_le_bytes());
    msg[9] = mode;
    msg
}

#[test]
fn routing_control_scoped_to_device() {
    for enabled in [true, false] {
        assert_eq!(encode_shared_routing(0x010203040506, enabled),
            [0x2a,6,5,4,3,2,1,0,0,enabled as u8]);
    }
}

fn service_supervisor(shared: Arc<Mutex<Option<Arc<OwnedPipe>>>>, on_state: impl Fn(u8, String) + Send + 'static) {
    loop {
        let path = wide(SERVICE_PIPE);
        let h = unsafe {
            CreateFileW(
                path.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                ptr::null_mut(),
            )
        };
        if h == INVALID_HANDLE_VALUE || h.is_null() {
            on_state(BRIDGE_OFFLINE, "service pipe unavailable".into());
            thread::sleep(Duration::from_secs(2));
            continue;
        }
        let mode: u32 = PIPE_READMODE_MESSAGE;
        if unsafe { SetNamedPipeHandleState(h, &mode, ptr::null(), ptr::null()) } == 0 {
            unsafe { CloseHandle(h) };
            on_state(BRIDGE_OFFLINE, "service pipe handshake failed".into());
            thread::sleep(Duration::from_secs(2));
            continue;
        }
        // One shared owner: `shared` (for `retry()` / `close()`) and this loop.
        // The handle closes only when both clones are gone.
        let pipe = Arc::new(OwnedPipe(h));
        *shared.lock().unwrap() = Some(pipe.clone());

        let event = unsafe { CreateEventW(ptr::null(), 0, 0, ptr::null()) };
        if event.is_null() {
            *shared.lock().unwrap() = None;
            drop(pipe); // last Arc → OwnedPipe::drop closes the handle
            thread::sleep(Duration::from_secs(2));
            continue;
        }
        let mut buf = vec![0u8; 4096];
        loop {
            match unsafe { ov_read(pipe.0, event, &mut buf, INFINITE) } {
                Ok(0) => break,
                Ok(n) => {
                    if let Some((state, detail)) = parse_service_state(&buf[..n]) {
                        on_state(state, detail);
                    }
                }
                Err(_) => break,
            }
        }
        unsafe { CloseHandle(event) };
        *shared.lock().unwrap() = None;
        // Read loop exited / pipe broken: report offline right away so the UI does
        // not keep showing a stale "running" while the supervisor reconnects.
        on_state(BRIDGE_OFFLINE, "bridge disconnected".into());
        // Drop our clone; if `close()` already took the shared one this is the last
        // `Arc`, whose `OwnedPipe::drop` cancels + closes exactly once.
        drop(pipe);
        thread::sleep(Duration::from_secs(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handshake_is_ap_plus_le_addr() {
        let addr: u64 = 0x1122_3344_5566_7788;
        let hs = encode_handshake(addr);
        assert_eq!(hs.len(), 10);
        assert_eq!(&hs[..2], b"AP");
        assert_eq!(&hs[2..], &addr.to_le_bytes());
        // Known-address vector: 0x20bd1d72909c → 9c 90 72 1d bd 20 00 00
        let hs2 = encode_handshake(0x0000_20bd_1d72_909c);
        assert_eq!(&hs2[2..], &[0x9c, 0x90, 0x72, 0x1d, 0xbd, 0x20, 0x00, 0x00]);
    }

    #[test]
    fn connect_ack_parses_0x02() {
        assert_eq!(parse_connect_ack(&[0x02, 0, 0, 0, 0]), Some(0));
        assert_eq!(parse_connect_ack(&[0x02, 0x01, 0x00, 0x00, 0x00]), Some(1));
        assert_eq!(parse_connect_ack(&[0x02, 0xff, 0x00, 0x00, 0x00]), Some(255));
        // Wrong opcode / too short.
        assert_eq!(parse_connect_ack(&[0x00, 0, 0, 0, 0]), None);
        assert_eq!(parse_connect_ack(&[0x02, 0, 0]), None);
    }

    #[test]
    fn aap_frame_decodes_all_opcodes() {
        assert_eq!(
            parse_aap_frame(&[0x00, 1, 2, 3, 4]),
            Frame::Data(vec![1, 2, 3, 4])
        );
        assert_eq!(parse_aap_frame(&[0x00]), Frame::Data(vec![]));
        assert_eq!(
            parse_aap_frame(&[0x01, 0x05, 0x00, 0x00, 0x00]),
            Frame::Disconnected(5)
        );
        // Short 0x01 still disconnects, err defaults to 0.
        assert_eq!(parse_aap_frame(&[0x01]), Frame::Disconnected(0));
        assert_eq!(parse_aap_frame(&[0x03, 0x01]), Frame::CallAudio(true));
        assert_eq!(parse_aap_frame(&[0x03, 0x00]), Frame::CallAudio(false));
        assert_eq!(parse_aap_frame(&[0x03]), Frame::CallAudio(false));
        assert_eq!(parse_aap_frame(&[0x99]), Frame::Unknown);
        assert_eq!(parse_aap_frame(&[]), Frame::Unknown);
    }

    #[test]
    fn service_state_parses_0x20() {
        // State byte uses the 0-based ServiceState values (1 = Running, 3 =
        // Unsupported); the parser hands the raw byte + detail straight through.
        assert_eq!(
            parse_service_state(&[0x20, 1, b'r', b'u', b'n']),
            Some((1, "run".to_string()))
        );
        assert_eq!(
            parse_service_state(&[0x20, 3]),
            Some((3, String::new()))
        );
        assert_eq!(parse_service_state(&[0x21, 2]), None);
        assert_eq!(parse_service_state(&[]), None);
    }

    #[test]
    fn bridge_state_names() {
        // Mirrors ServiceState in src/bridge/Protocol.cs (0-based).
        assert_eq!(bridge_state_name(0), "starting");
        assert_eq!(bridge_state_name(1), "running");
        assert_eq!(bridge_state_name(2), "native_guard");
        assert_eq!(bridge_state_name(3), "unsupported");
        assert_eq!(bridge_state_name(BRIDGE_OFFLINE), "offline");
        assert_eq!(bridge_state_name(9), "offline");
    }

    #[test]
    fn disconnect_acl_encodes_0x28_plus_le_mac() {
        let mac: u64 = 0x740EA472A516;
        let msg = encode_disconnect_acl(mac);
        assert_eq!(msg[0], 0x28);
        assert_eq!(&msg[1..9], &mac.to_le_bytes());
    }

    #[test]
    fn set_low_latency_encodes_0x29_plus_flag() {
        assert_eq!(encode_set_low_latency(true), [0x29, 1]);
        assert_eq!(encode_set_low_latency(false), [0x29, 0]);
    }

    #[test]
    fn restart_a2dp_encodes_0x2b_plus_le_mac_and_mode() {
        let mac: u64 = 0x740EA472A516;
        for force_bounce in [false, true] {
            let msg = encode_restart_a2dp(mac, force_bounce);
            assert_eq!(msg[0], 0x2b);
            assert_eq!(&msg[1..9], &mac.to_le_bytes());
            assert_eq!(msg[9], force_bounce as u8);
        }
    }

    #[test]
    fn peer_audio_hold_encodes_0x2c_plus_le_mac_and_mode() {
        let mac: u64 = 0x740EA472A516;
        for mode in [0u8, 1, 2] {
            let msg = encode_peer_audio_hold(mac, mode);
            assert_eq!(msg[0], 0x2c);
            assert_eq!(&msg[1..9], &mac.to_le_bytes());
            assert_eq!(msg[9], mode);
        }
    }
}
