//! sorapodsd — the Sorapods Windows daemon. Owns the exclusive AAP driver
//! handle, the AAP session, and the hi-res mic pipeline, and serves the tray /
//! full app over a named-pipe IPC (NDJSON). See ../../../docs/windows/daemon-ipc/PLAN.md.
//! Runs headless — no console window (it's spawned by the tray/app).

#![windows_subsystem = "windows"]
#![allow(dead_code, unused_assignments)]

// No longer called — kept for a quick revert if the stereo-restore ever proves
// necessary; see the note in set_mic(). (Crate-level allow(dead_code) covers it.)
mod a2dp;
mod aap;
mod bt;
mod case_battery;
mod devnode;
mod driver;
mod eld;
mod gatt;
mod hearing;
mod hr;
mod hrdb;
mod le;
mod media;
mod micpipe;
mod output_route;
mod preconnect;
mod rename;
mod routing_sdp;
mod smart_routing;
mod volume;
mod wear_route;

use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use sorapods_ipc as ipc;
use sorapods_ipc::{
    from_line, to_line, Command, Event, Snapshot, PIPE_CMDS, PIPE_EVENTS, PIPE_L2CAP_RX,
    PIPE_L2CAP_TX,
};

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, ERROR_PIPE_CONNECTED, HANDLE,
    INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
use windows_sys::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows_sys::Win32::Storage::FileSystem::{ReadFile, WriteFile, PIPE_ACCESS_DUPLEX};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES,
    PIPE_WAIT,
};
use windows_sys::Win32::System::Threading::CreateMutexW;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Frame a raw AAP packet for the L2CAP proxy: u16 LE length, then the bytes.
fn frame(packet: &[u8]) -> Vec<u8> {
    let mut f = Vec::with_capacity(packet.len() + 2);
    f.extend_from_slice(&(packet.len() as u16).to_le_bytes());
    f.extend_from_slice(packet);
    f
}

/// ISO 8601 UTC, e.g. `2026-09-30T18:06:02.071Z`. The date and the `Z` are there
/// so nobody has to guess the time zone when matching log lines with a bug report
/// or another log (a bare HH:MM:SS in UTC read as an hour off in Portugal).
fn utc_timestamp(d: std::time::Duration) -> String {
    let secs = d.as_secs();
    let (days, tod) = ((secs / 86_400) as i64, secs % 86_400);
    // Days since 1970-01-01 to a civil date (Howard Hinnant's civil_from_days).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + if month <= 2 { 1 } else { 0 };
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        tod / 3600,
        (tod % 3600) / 60,
        tod % 60,
        d.subsec_millis()
    )
}

pub(crate) fn log(s: &str) {
    use std::io::Write;
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(utc_timestamp)
        .unwrap_or_default();
    if let Ok(la) = std::env::var("LOCALAPPDATA") {
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(format!("{la}\\Sorapods\\daemon.log"))
        {
            let _ = writeln!(f, "{ts} {s}");
        }
    }
}

fn battery_text(b: &sorapods_ipc::Battery, connected: bool) -> String {
    if !connected {
        return "Disconnected".to_string();
    }
    let f = |v: Option<u8>| v.map(|p| format!("{p}%")).unwrap_or_else(|| "—".into());
    let mut text = format!("Left {}   Right {}", f(b.left), f(b.right));
    if b.case_source == ipc::CaseSource::Aap {
        text.push_str(&format!("   Case {}", f(b.case)));
    }
    text
}

/// Format an optional percent for the battery diagnostic log.
fn fmt_pct(v: Option<u8>) -> String {
    v.map(|p| format!("{p}%")).unwrap_or_else(|| "—".into())
}

/// Owns a client's pipe HANDLE; closes it once both the reader and writer
/// threads have dropped their `Arc<Pipe>`. Duplex pipes allow the reader and
/// writer to use the same handle concurrently.
struct Pipe(HANDLE);
impl Drop for Pipe {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}
unsafe impl Send for Pipe {}
unsafe impl Sync for Pipe {}

/// Outgoing queue to one client (drained by its writer thread — so a slow client
/// never blocks the session/broadcast, i.e. async delivery).
type ClientTx = std::sync::mpsc::Sender<Vec<u8>>;

/// Everything the session, poll and IPC threads share.
#[derive(Clone)]
struct Ctx {
    state: Arc<Mutex<Snapshot>>,
    /// Heart-rate tracking database (writer thread handle).
    hr_db: hrdb::HrDb,
    clients: Arc<Mutex<Vec<ClientTx>>>,
    /// Raw-L2CAP proxy clients (the full app): each incoming AAP packet is
    /// forwarded to them (length-prefixed) so the app runs its session over us.
    l2cap_clients: Arc<Mutex<Vec<ClientTx>>>,
    /// The last battery + ANC packets (raw), keyed by kind (0=battery, 1=ANC),
    /// replayed to a newly-attached app so it shows the current state without us
    /// re-requesting (which cuts audio).
    replay: Arc<Mutex<std::collections::HashMap<u8, Vec<u8>>>>,
    driver_cell: Arc<Mutex<Option<driver::Driver>>>,
    mic_on: Arc<AtomicBool>,
    auto_mode: Arc<AtomicBool>,
    /// AirPods Pro 3 heart-rate monitoring is on (opt-in — off by default). When
    /// set, `run_receiver` feeds each recv chunk into the RTBuddy HR decoder.
    hr_on: Arc<AtomicBool>,
    /// Set by `run_receiver` the moment the decoder yields its first BPM sample.
    /// The HR retry thread polls this to know an enable attempt actually took
    /// (the RTBuddy stream almost never starts on the first try) — cleared before
    /// each attempt. This is the run_receiver↔retry-thread rendezvous.
    hr_got_sample: Arc<AtomicBool>,
    /// Set by `run_receiver` when an HR-prefixed frame arrives (the HEARTRATE
    /// service is streaming, even if it carries no reading payload yet). Once the
    /// service is live the retry campaign stops churning STOP/re-init and just
    /// keeps the stream open, so a reading can land whenever the sensor produces
    /// one (it may take real sustained activity). Cleared before each attempt.
    hr_stream_live: Arc<AtomicBool>,
    /// True while an HR retry thread is live. A one-thread guard so rapid on/off
    /// never stacks two retry campaigns over the one driver.
    hr_retrying: Arc<AtomicBool>,
    /// The user accepted the "connect?" prompt — the session may start.
    connect_requested: Arc<AtomicBool>,
    /// Set by the "Repair connection" command: asks `run_receiver` to drop + reopen
    /// the driver (fresh AAP session + ATT channel) to recover a wedged / desynced
    /// link. run_receiver clears it.
    wants_reconnect: Arc<AtomicBool>,
    pipe: Arc<micpipe::MicPipeCell>,
    /// Conversational Awareness volume duck — shared so `apply_command` can
    /// restore the volume if the user turns CA off mid-duck (no end event comes).
    conv_duck: Arc<Mutex<volume::ConvDuck>>,
    /// Latest rename seen on the app→driver proxy + when. Flushed to an overlay
    /// once it settles (the app may send several as you type), so there's a
    /// visible "Renamed to X" confirmation.
    pending_rename: Arc<Mutex<Option<(String, Instant)>>>,
    /// The ANC mode last commanded by the user + when. Used to ignore the
    /// transitional ANC echoes the AirPods emit while switching modes quickly
    /// (they briefly report Off), so the UI/toasts don't flicker through Off.
    anc_cmd: Arc<Mutex<Option<(u8, Instant)>>>,
    /// True while an audio-reclaim campaign is running — one at a time, so a
    /// burst of losses can't stack campaigns fighting each other for the buds.
    reclaiming: Arc<AtomicBool>,
    /// Set whenever we lose the AirPods to another device; consumed by the next
    /// successful handshake, which then rebuilds the audio route. See
    /// `force_audio_rebuild` for why a plain reconnect is not enough.
    audio_rebuild_pending: Arc<AtomicBool>,
    /// The user pressed Disconnect. Distinguishes "we are idle because you told us
    /// to let go" from "we are idle because another device took the buds" — only
    /// the second may resume by itself. Cleared by Connect / Repair.
    user_disconnected: Arc<AtomicBool>,
    /// Latest BLE `0x07` proximity advert: when it arrived and whether the buds
    /// were "awake" (lid open OR a bud out of the case). The playback
    /// watcher uses this to be sure the buds are actually near/in ears before it
    /// pages them for a playback-driven switch (never page a cased pair).
    ble_awake: Arc<Mutex<Option<(Instant, bool)>>>,
    /// A bounded automatic page. Manual connects retain the longer timeout.
    auto_attempt: Arc<Mutex<Option<AutoAttempt>>>,
    preconnect: Arc<Mutex<preconnect::Preconnect>>,
    /// Monotonic generation for delayed case-exit preconnect timers (phone
    /// head-start). Any cancellation or newer trigger bumps this.
    preconnect_gen: Arc<AtomicU64>,
    /// Active delayed case-exit preconnect generation (`0` when no timer is waiting).
    preconnect_pending_gen: Arc<AtomicU64>,
    wear: Arc<AtomicU16>,
    // Acquire after state, never before it.
    case_meter: Arc<Mutex<case_battery::Meter>>,
    /// When the last reclaim campaign ended. Cooldown: a phone that really owns
    /// the buds (a call — tier 1 on its side) must not be fought over and over.
    last_reclaim: Arc<Mutex<Option<Instant>>>,
    /// When "Repair connection" last ran. Debounce: a frustrated double/triple
    /// click drops and reopens the exclusive driver handle several times a
    /// second, and that churn is exactly what leaves the devnode in Code 38.
    last_repair: Arc<Mutex<Option<Instant>>>,
    dev_name: Arc<Mutex<String>>,
    /// Stereo-Lock setting (mirrors bt's global; persisted to config.json). Locked
    /// by default: A2DP stereo only, Hands-Free disabled.
    stereo_lock: Arc<AtomicBool>,
    /// Auto-switch to this PC when audible playback starts while AirPods are
    /// awake nearby (persisted to config.json; default `true`).
    playback_auto_switch: Arc<AtomicBool>,
    routing: Arc<Mutex<Option<smart_routing::Router>>>,
    /// User's persisted/toggled opt-in for experimental two-host routing.
    /// Kept separate from `routing.is_some()` so startup / bridge-restart SDP
    /// registration can retry if the virtual Bluetooth radio is still coming up.
    experimental_routing_wanted: Arc<AtomicBool>,
    /// Monotonic generation for async SDP registration / republish retries.
    routing_sdp_gen: Arc<AtomicU64>,
    /// Desired bridge `0x2C SetPeerAudioHold` mode (0=off+release, 1=hold, 2=off without auto-start).
    peer_audio_hold_target: Arc<AtomicU8>,
    /// Last `0x2C SetPeerAudioHold` mode written to the bridge (`u8::MAX` until synced).
    peer_audio_hold_sent: Arc<Mutex<u8>>,
    /// In-ear detection auto-pause/resume (persisted to config.json; default `true`).
    ear_detection_enabled: Arc<AtomicBool>,
    /// Low-latency A2DP mode — mask AAC via bridge AVDTP proxy to force SBC
    /// (persisted to config.json; default `false`).
    low_latency_mode: Arc<AtomicBool>,
    /// Monotonic generation for low-latency codec-switch reconnect tasks. Any
    /// newer SetLowLatency / Disconnect / Connect / Repair bumps this so a
    /// stale 1.5 s delayed reconnect aborts cleanly instead of overriding the
    /// user's latest action (Issue 06).
    low_latency_gen: Arc<AtomicU64>,
    codec_switch: Arc<Mutex<CodecSwitch>>,
    /// AirPodsBridge.Service state listener (for `RetryBridge`). `None` until the
    /// supervisor is started in `main`.
    bridge: Arc<Mutex<Option<driver::BridgeService>>>,
    mac: u64,
}

impl Ctx {
    fn cancel_codec_switch(&self) {
        let mut switch = self.codec_switch.lock().unwrap();
        self.low_latency_gen.fetch_add(1, Ordering::SeqCst);
        *switch = CodecSwitch::default();
    }

    fn set_wear(&self, transition: Option<bool>) {
        if let Some(cased) = transition {
            let status = if cased { output_route::CASE } else { output_route::OUT };
            self.wear.store(status, Ordering::Release);
            log(if cased { "output: both in case" } else { "output: bud out" });
        }
    }

    fn cancel_delayed_preconnect(&self, rearm_exit: bool) -> bool {
        self.preconnect_gen.fetch_add(1, Ordering::SeqCst);
        let was_pending = self.preconnect_pending_gen.swap(0, Ordering::SeqCst) != 0;
        if rearm_exit && was_pending {
            self.preconnect.lock().unwrap().cancel_pending_exit();
        }
        was_pending
    }

    fn schedule_delayed_preconnect(&self, delay: Duration) {
        if delay.is_zero() {
            self.cancel_delayed_preconnect(false);
            self.request_auto_connection(true);
            return;
        }
        let my_gen = self.preconnect_gen.fetch_add(1, Ordering::SeqCst) + 1;
        self.preconnect_pending_gen.store(my_gen, Ordering::SeqCst);
        let ctx = self.clone();
        thread::spawn(move || {
            ensure_com_on_this_thread();
            let deadline = Instant::now() + delay;
            loop {
                if ctx.preconnect_gen.load(Ordering::SeqCst) != my_gen {
                    return;
                }
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                thread::sleep((deadline - now).min(Duration::from_millis(100)));
            }
            if ctx
                .preconnect_pending_gen
                .compare_exchange(my_gen, 0, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
            {
                return;
            }
            let now = Instant::now();
            let (connected, experimental, enabled, bridge_running) = {
                let s = ctx.state.lock().unwrap();
                (
                    s.connected,
                    s.experimental_routing,
                    s.playback_auto_switch,
                    s.bridge_state == "running",
                )
            };
            let os_connected = mac_connected_if_valid(ctx.mac);
            let connect_requested = ctx.connect_requested.load(Ordering::Acquire);
            let user_disconnected = ctx.user_disconnected.load(Ordering::Acquire);
            let awake_recent = ble_awake_recently(
                *ctx.ble_awake.lock().unwrap(),
                now,
                Duration::from_secs(30),
            );
            let audible = volume::any_render_audible();
            let mic = ctx.mic_on.load(Ordering::Relaxed);
            if !bridge_running
                && ctx.preconnect_gen.load(Ordering::SeqCst) == my_gen
                && !connected
                && !os_connected
                && experimental
                && enabled
                && !connect_requested
                && !user_disconnected
                && !mic
                && !audible
                && awake_recent
            {
                ctx.preconnect.lock().unwrap().defer_at(now);
                log("routing: delayed preconnect deferred (bridge went offline during phone head-start)");
                return;
            }
            if !should_fire_delayed_preconnect(
                my_gen,
                ctx.preconnect_gen.load(Ordering::SeqCst),
                connected,
                os_connected,
                experimental,
                enabled,
                bridge_running,
                connect_requested,
                user_disconnected,
                mic,
                audible,
                awake_recent,
            ) {
                log("routing: skipped delayed preconnect (state changed during phone head-start)");
                return;
            }
            ctx.request_auto_connection(true);
        });
    }

    // Serialize the BLE callback and the playback watcher. Only the winner
    // should ask Windows to bring up A2DP. The receiver consumes the intent.
    fn request_auto_connection(&self, passive: bool) {
        self.start_auto_connection(passive, false);
    }

    fn start_auto_connection(&self, passive: bool, retried: bool) {
        let mut pending = self.auto_attempt.lock().unwrap();
        if self.user_disconnected.load(Ordering::Acquire)
            || !self.playback_auto_switch.load(Ordering::Relaxed)
        {
            return;
        }
        let s = self.state.lock().unwrap();
        if s.connected || (passive && !s.experimental_routing) {
            return;
        }
        drop(s);
        if self.connect_requested
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        self.cancel_delayed_preconnect(false);
        let started = Instant::now();
        *pending = Some(AutoAttempt::start(passive, started, retried));
        self.preconnect.lock().unwrap().clear_unavailable();
        let ctx_res = self.clone();
        if passive {
            log("routing: preconnect requested");
            audio_request_on_result(self.mac, true, "preconnect", move |ok| {
                if !ok {
                    ctx_res.note_auto_audio_unavailable(started, true);
                }
            });
        } else {
            log("auto-switch: PC playback detected while AirPods awake nearby → switching to PC");
            audio_request_on_result(self.mac, true, "playback-switch", move |ok| {
                if !ok {
                    ctx_res.note_auto_audio_unavailable(started, false);
                }
            });
        }
    }

    fn note_auto_audio_unavailable(&self, started: Instant, passive: bool) {
        let mut pending = self.auto_attempt.lock().unwrap();
        let Some(a) = pending.as_mut().filter(|a| a.started == started && !a.retried) else {
            return;
        };
        a.device_unavailable = true;
        if passive {
            self.preconnect.lock().unwrap().mark_unavailable();
        }
    }

    /// Called when `AirPodsBridgeService` transitions to `running` (e.g. after
    /// wake from sleep). If an automatic preconnect failed because Windows had
    /// no Bluetooth audio endpoint ready yet, perform at most one recovery retry
    /// while the buds are nearby and auto-switching is allowed (Issue 01).
    fn on_bridge_running(&self) {
        if self.mac == 0 {
            return;
        }
        let now = Instant::now();
        let nearby = ble_awake_recently(*self.ble_awake.lock().unwrap(), now, Duration::from_secs(30));
        let user_disc = self.user_disconnected.load(Ordering::Acquire);
        let auto_on = self.playback_auto_switch.load(Ordering::Relaxed);
        let (connected, experimental) = {
            let s = self.state.lock().unwrap();
            if s.bridge_state != "running" {
                return;
            }
            (s.connected, s.experimental_routing)
        };
        let os_connected = bt::is_connected(self.mac);
        let eligible = !connected && !os_connected && !user_disc && auto_on && experimental;

        // Case 1: an automatic attempt is still in flight.
        {
            let mut pending = self.auto_attempt.lock().unwrap();
            if let Some(a) = pending.as_mut() {
                a.bridge_recovered = true;
                if a.device_unavailable && !a.retried && eligible && nearby && self.connect_requested.load(Ordering::Acquire) {
                    a.retried = true;
                    a.device_unavailable = false;
                    a.bridge_recovered = false;
                    a.started = now;
                    if a.passive {
                        self.preconnect.lock().unwrap().consume_retry();
                    }
                    log("routing: bridge recovered after unavailable BT audio device — retrying preconnect once");
                    audio_request(self.mac, true, "bridge-recovery-retry");
                    return;
                }
                if !eligible {
                    self.preconnect.lock().unwrap().clear_unavailable();
                }
                return;
            }
        }

        // A delayed first page still has its retry. A recovery page after
        // timeout has already spent it, even if playback subsequently starts.
        let can_start = eligible && !self.connect_requested.load(Ordering::Acquire);
        let (retry, first_at) = {
            let mut pre = self.preconnect.lock().unwrap();
            let retry = pre.recover_after_unavailable(nearby, can_start);
            let first_at = pre.take_deferred_at(now, can_start && nearby && !retry);
            (retry, first_at)
        };
        if retry {
            log("routing: bridge restored, retrying unavailable preconnect once");
            self.start_auto_connection(true, true);
        } else if let Some(at) = first_at {
            let remaining = PRECONNECT_PHONE_HEAD_START
                .saturating_sub(now.saturating_duration_since(at));
            if remaining > Duration::ZERO {
                log(&format!(
                    "routing: bridge restored, yielding {}ms for phone before deferred preconnect",
                    remaining.as_millis()
                ));
                self.schedule_delayed_preconnect(remaining);
            } else {
                log("routing: bridge restored, starting deferred preconnect");
                self.start_auto_connection(true, false);
            }
        }
    }

    fn sync_routing_control(&self) {
        if self.mac == 0 { return; }
        let wanted = self.experimental_routing_wanted.load(Ordering::Acquire);
        let active = self.state.lock().unwrap().experimental_routing;
        if wanted && !active {
            // SDP registration is still retrying while the virtual radio initializes;
            // do not send `false` and wipe the bridge's persisted SharedRouting + bootstrap SDP.
            log("bridge: deferring shared routing sync until daemon SDP is registered");
            return;
        }
        let bridge = self.bridge.lock().unwrap();
        if let Some(svc) = bridge.as_ref() {
            let sent = svc.set_shared_routing(self.mac, active);
            log(&format!("bridge: shared routing control enabled={active} sent={sent}"));
        }
    }

    fn sync_peer_audio_hold(&self) {
        if self.mac == 0 {
            return;
        }
        let (connected, experimental, bridge_running) = {
            let s = self.state.lock().unwrap();
            (s.connected, s.experimental_routing, s.bridge_state == "running")
        };
        let pull = self.playback_auto_switch.load(Ordering::Relaxed);
        let mic = self.mic_on.load(Ordering::Relaxed);
        let (confirmed, hold) = if connected && experimental {
            self.routing
                .lock()
                .unwrap()
                .as_ref()
                .map(|r| (r.session.confirmed(), r.session.should_hold_windows_start(pull, mic)))
                .unwrap_or((false, false))
        } else {
            (false, false)
        };
        let target = compute_peer_audio_hold_mode(connected, experimental, confirmed, pull, mic, hold);
        let prev = self.peer_audio_hold_target.swap(target, Ordering::SeqCst);
        if !bridge_running {
            return;
        }
        if prev == target && *self.peer_audio_hold_sent.lock().unwrap() == target {
            return;
        }
        let ctx = self.clone();
        thread::spawn(move || ctx.flush_peer_audio_hold());
    }

    fn flush_peer_audio_hold(&self) {
        let mut sent = self.peer_audio_hold_sent.lock().unwrap();
        loop {
            let target = self.peer_audio_hold_target.load(Ordering::SeqCst);
            if *sent == target {
                return;
            }
            let ok = self
                .bridge
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|svc| svc.set_peer_audio_hold(self.mac, target));
            if !ok {
                return;
            }
            *sent = target;
            log(&format!("bridge: peer audio hold mode={target}"));
        }
    }

    /// Ensure the temporary Apple PnP SDP record is published on the current
    /// local Bluetooth radio whenever `experimental_routing_wanted` is true.
    /// Retries briefly while Windows finishes initializing a freshly attached
    /// virtual Bluetooth adapter (e.g. after service restart or sleep/resume).
    fn ensure_routing_sdp(&self, republish: bool, why: &str) {
        if !self.experimental_routing_wanted.load(Ordering::Acquire) {
            return;
        }
        if !republish && self.routing.lock().unwrap().is_some() {
            return;
        }
        let gen = self.routing_sdp_gen.fetch_add(1, Ordering::SeqCst) + 1;
        if republish {
            // Drop stale SDP handle from the previous virtual radio instance
            // outside the lock before registering on the newly attached radio.
            let old = self.routing.lock().unwrap().take();
            drop(old);
            self.state.lock().unwrap().experimental_routing = false;
        }
        let mut last_err = None;
        for attempt in 0..16 {
            if !self.experimental_routing_wanted.load(Ordering::Acquire)
                || self.routing_sdp_gen.load(Ordering::Acquire) != gen
            {
                return;
            }
            match smart_routing::Router::new() {
                Ok(mut r) => {
                    let mut slot = self.routing.lock().unwrap();
                    if !self.experimental_routing_wanted.load(Ordering::Acquire)
                        || self.routing_sdp_gen.load(Ordering::Acquire) != gen
                    {
                        return;
                    }
                    if self.state.lock().unwrap().connected {
                        if let Some(drv) = self.driver_cell.lock().unwrap().clone() {
                            r.open(&drv, false);
                        }
                    }
                    *slot = Some(r);
                    drop(slot);
                    self.state.lock().unwrap().experimental_routing = true;
                    log(&format!("routing: SDP enabled=true ({why}, attempt={})", attempt + 1));
                    self.sync_routing_control();
                    self.push_state();
                    return;
                }
                Err(e) => {
                    last_err = Some(e);
                    thread::sleep(Duration::from_millis(250));
                }
            }
        }
        if let Some(e) = last_err {
            log(&format!("routing: SDP publish failed after retries ({why}): {e}"));
        }
    }

    fn routing_peer(&self) -> bool {
        self.routing.lock().unwrap().as_ref().is_some_and(|r| r.session.has_peer())
    }

    /// Queue one NDJSON event for every client (never blocks — each client's
    /// writer thread drains its own queue). Drops clients whose writer has gone.
    fn send_event(&self, ev: &Event) {
        let bytes = to_line(ev).into_bytes();
        let mut clients = self.clients.lock().unwrap();
        clients.retain(|tx| tx.send(bytes.clone()).is_ok());
    }

    /// Broadcast the current state (with the live mic/auto flags folded in).
    fn push_state(&self) {
        let snap = {
            let mut s = self.state.lock().unwrap();
            let connected = s.connected;
            if !connected { s.multipoint.clear(); }
            self.case_meter.lock().unwrap().expire(&mut s.battery, connected, case_battery::now());
            s.mic_recording = self.mic_on.load(Ordering::Relaxed);
            s.mic_available = self.pipe.is_open();
            s.auto_mode = self.auto_mode.load(Ordering::Relaxed);
            s.dev_name = self.dev_name.lock().unwrap().clone();
            s.stereo_lock = self.stereo_lock.load(Ordering::Relaxed);
            s.playback_auto_switch = self.playback_auto_switch.load(Ordering::Relaxed);
            s.ear_detection_enabled = self.ear_detection_enabled.load(Ordering::Relaxed);
            s.low_latency_mode = self.low_latency_mode.load(Ordering::Relaxed);
            s.clone()
        };
        self.send_event(&Event::State(snap));
    }

    /// Broadcast a notification for clients to render.
    fn overlay(&self, body: &str) {
        self.send_event(&Event::Overlay {
            title: self.dev_name.lock().unwrap().clone(),
            body: body.to_string(),
        });
    }

    /// Forward one raw AAP packet (length-prefixed: u16 LE + bytes) to every
    /// L2CAP-proxy client (the app). Never blocks — per-client writer threads.
    fn forward_l2cap(&self, packet: &[u8]) {
        let mut clients = self.l2cap_clients.lock().unwrap();
        if clients.is_empty() {
            return;
        }
        let f = frame(packet);
        clients.retain(|tx| tx.send(f.clone()).is_ok());
    }

    /// Remember a state packet (kind 0=battery, 1=ANC) to replay to new apps.
    fn cache_replay(&self, kind: u8, packet: &[u8]) {
        self.replay.lock().unwrap().insert(kind, packet.to_vec());
    }

    /// Read the live WASAPI volume/mute into the snapshot; push only on change so
    /// we don't spam clients. The caller's thread must have COM initialized.
    fn sync_volume(&self) {
        let vol = volume::get().unwrap_or(0);
        let muted = volume::is_muted();
        let changed = {
            let mut s = self.state.lock().unwrap();
            let c = s.volume != vol || s.muted != muted;
            s.volume = vol;
            s.muted = muted;
            c
        };
        if changed {
            self.push_state();
        }
    }
}

/// Write the whole buffer to a pipe handle. Returns false if the client is gone.
unsafe fn write_all(h: HANDLE, buf: &[u8]) -> bool {
    let mut off = 0usize;
    while off < buf.len() {
        let mut written = 0u32;
        let ok = WriteFile(
            h,
            buf[off..].as_ptr(),
            (buf.len() - off) as u32,
            &mut written,
            ptr::null_mut(),
        );
        if ok == 0 || written == 0 {
            return false;
        }
        off += written as usize;
    }
    true
}

/// Per-client reader: parse NDJSON commands and apply them until it disconnects.
fn client_reader(pipe: Arc<Pipe>, ctx: Ctx) {
    volume::init(); // this thread applies StepVolume/ToggleMute (WASAPI needs COM)
    let h = pipe.0;
    let mut buf = [0u8; 4096];
    let mut acc = String::new();
    loop {
        let mut read = 0u32;
        let ok =
            unsafe { ReadFile(h, buf.as_mut_ptr(), buf.len() as u32, &mut read, ptr::null_mut()) };
        if ok == 0 || read == 0 {
            break; // disconnected
        }
        acc.push_str(&String::from_utf8_lossy(&buf[..read as usize]));
        while let Some(nl) = acc.find('\n') {
            let line: String = acc.drain(..=nl).collect();
            if let Some(cmd) = from_line::<Command>(&line) {
                apply_command(&ctx, cmd);
            }
        }
    }
    // The pipe closes once this Arc and the writer thread's Arc both drop.
}

/// Build a security descriptor that lets same-user clients connect (the default
/// null descriptor denies them). Leaks one small SD per server — negligible.
unsafe fn pipe_sa(psd: &mut PSECURITY_DESCRIPTOR) -> SECURITY_ATTRIBUTES {
    let sddl = wide("D:(A;;GA;;;AU)(A;;GA;;;SY)");
    let ok = ConvertStringSecurityDescriptorToSecurityDescriptorW(
        sddl.as_ptr(),
        1, // SDDL_REVISION_1
        psd,
        ptr::null_mut(),
    );
    SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: if ok != 0 { *psd } else { ptr::null_mut() },
        bInheritHandle: 0,
    }
}

/// Create one pipe instance and block until a client connects; returns its handle.
unsafe fn accept(name: &[u16], sa: *const SECURITY_ATTRIBUTES) -> Option<HANDLE> {
    let h = CreateNamedPipeW(
        name.as_ptr(),
        PIPE_ACCESS_DUPLEX,
        PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
        PIPE_UNLIMITED_INSTANCES,
        4096,
        4096,
        0,
        sa,
    );
    if h == INVALID_HANDLE_VALUE {
        thread::sleep(Duration::from_secs(1));
        return None;
    }
    // ERROR_PIPE_CONNECTED = the client beat us to it (still a success).
    let ok = ConnectNamedPipe(h, ptr::null_mut());
    if ok == 0 && GetLastError() != ERROR_PIPE_CONNECTED {
        CloseHandle(h);
        return None;
    }
    Some(h)
}

/// Events pipe: the daemon only WRITES here (one direction → no sync-handle
/// serialization). Each client gets a queue drained by its own writer thread.
unsafe fn events_server(ctx: Ctx) {
    let name = wide(PIPE_EVENTS);
    let mut psd: PSECURITY_DESCRIPTOR = ptr::null_mut();
    let sa = pipe_sa(&mut psd);
    loop {
        let h = match accept(&name, &sa) {
            Some(h) => h,
            None => continue,
        };
        let pipe = Arc::new(Pipe(h));
        let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
        let n = {
            let mut cl = ctx.clients.lock().unwrap();
            cl.push(tx);
            cl.len()
        };
        log(&format!("events: client connected ({n} total)"));
        let p = pipe.clone();
        thread::spawn(move || {
            for msg in rx {
                if !unsafe { write_all(p.0, &msg) } {
                    break;
                }
            }
        });
        ctx.push_state(); // greet the newcomer
    }
}

/// Commands pipe: the daemon only READS here (one direction). Commands are
/// global, so any client's commands just apply to the daemon.
unsafe fn cmds_server(ctx: Ctx) {
    let name = wide(PIPE_CMDS);
    let mut psd: PSECURITY_DESCRIPTOR = ptr::null_mut();
    let sa = pipe_sa(&mut psd);
    loop {
        let h = match accept(&name, &sa) {
            Some(h) => h,
            None => continue,
        };
        log("cmds: client connected");
        let pipe = Arc::new(Pipe(h));
        let c = ctx.clone();
        thread::spawn(move || client_reader(pipe, c));
    }
}

/// L2CAP-RX pipe: the daemon only WRITES forwarded AAP packets here (→ the app).
unsafe fn l2cap_rx_server(ctx: Ctx) {
    let name = wide(PIPE_L2CAP_RX);
    let mut psd: PSECURITY_DESCRIPTOR = ptr::null_mut();
    let sa = pipe_sa(&mut psd);
    loop {
        let h = match accept(&name, &sa) {
            Some(h) => h,
            None => continue,
        };
        let pipe = Arc::new(Pipe(h));
        let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
        // Replay the cached battery/ANC packets so the app shows current state
        // immediately (without us re-requesting, which would cut audio).
        for pkt in ctx.replay.lock().unwrap().values() {
            let _ = tx.send(frame(pkt));
        }
        ctx.l2cap_clients.lock().unwrap().push(tx);
        log("l2cap-rx: app attached");
        let p = pipe.clone();
        thread::spawn(move || {
            for msg in rx {
                if !unsafe { write_all(p.0, &msg) } {
                    break;
                }
            }
        });
    }
}

/// L2CAP-TX pipe: the daemon only READS the app's outgoing AAP packets and sends
/// them to the driver — dropping the setup packets it already sent itself.
unsafe fn l2cap_tx_server(ctx: Ctx) {
    let name = wide(PIPE_L2CAP_TX);
    let mut psd: PSECURITY_DESCRIPTOR = ptr::null_mut();
    let sa = pipe_sa(&mut psd);
    loop {
        let h = match accept(&name, &sa) {
            Some(h) => h,
            None => continue,
        };
        log("l2cap-tx: app attached");
        let pipe = Arc::new(Pipe(h));
        let c = ctx.clone();
        thread::spawn(move || l2cap_reader(pipe, c));
    }
}

/// A setup packet the daemon already sent — re-sending it re-negotiates the audio
/// profile and cuts sound, so we drop the app's copy.
fn is_setup(p: &[u8]) -> bool {
    p == aap::HANDSHAKE.as_slice()
        || p == aap::SET_FEATURES.as_slice()
        || p == aap::REQUEST_NOTIFS.as_slice()
}

/// Read length-prefixed ([u16 LE len][bytes]) AAP packets from the app → driver.
fn l2cap_reader(pipe: Arc<Pipe>, ctx: Ctx) {
    let h = pipe.0;
    let mut acc: Vec<u8> = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let mut read = 0u32;
        let ok =
            unsafe { ReadFile(h, buf.as_mut_ptr(), buf.len() as u32, &mut read, ptr::null_mut()) };
        if ok == 0 || read == 0 {
            break;
        }
        acc.extend_from_slice(&buf[..read as usize]);
        while acc.len() >= 2 {
            let len = u16::from_le_bytes([acc[0], acc[1]]) as usize;
            if acc.len() < 2 + len {
                break;
            }
            let packet = acc[2..2 + len].to_vec();
            acc.drain(..2 + len);
            if !is_setup(&packet) {
                // The app renames over the proxy; remember the latest name so we
                // can show a "Renamed to X" confirmation once typing settles.
                if let Some(name) = aap::parse_rename(&packet) {
                    *ctx.pending_rename.lock().unwrap() = Some((name, Instant::now()));
                }
                if let Some(drv) = ctx.driver_cell.lock().unwrap().clone() {
                    let _ = drv.send(&packet);
                }
            }
        }
    }
}

/// Audio-ownership priority, mirroring the hierarchy Apple itself routes by:
///
///   1. Calls / FaceTime (highest)  — steals the audio from anything
///   2. User-initiated playback     — steals it from other media
///   3. Background audio / system sounds — ignored unless manually triggered
///
/// An iPhone notification chime is **tier 3**. By Apple's own order it must not
/// take the AirPods away from a tier-1 or tier-2 session on this host — but the
/// buds hand them over anyway, and we don't control the buds' side. So we
/// enforce the rule from here: after a loss we reclaim the audio route only when
/// THIS host held tier 1 or tier 2 at the moment the link dropped.
///
/// At tier 3 we hold nothing worth defending, so we let go and wait for the BLE
/// watcher — the previous behaviour, unchanged. And when the *phone* is at tier 1
/// (a real call) it keeps the buds: our campaign is bounded and backs off, so the
/// higher tier still wins wherever it lives.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tier {
    /// Tier 1 — an app is capturing the AirPods microphone through us.
    Call,
    /// Tier 2 — a user-started playback session is running (SMTC says Playing).
    Playback,
    /// Tier 3 — nothing of ours is playing; a system sound at most.
    Background,
}

impl Tier {
    /// Tiers 1 and 2 own the route and are worth reclaiming; tier 3 is not.
    fn defends_audio(self) -> bool {
        self != Tier::Background
    }
    fn label(self) -> &'static str {
        match self {
            Tier::Call => "1/call",
            Tier::Playback => "2/playback",
            Tier::Background => "3/background",
        }
    }
}

// ---- Playback-driven smart switching (macOS-like) -------------------------
//
// The whole policy lives in these pure types so it can be unit-tested without
// threads, COM, or a real pair of AirPods. The playback watcher in `main()` feeds
// one `TickInput` per tick and applies the returned `Decisions` to the shared
// `Ctx`. Keeping the branch logic here (rather than inline in the thread) is the
// only way to cover the case matrix deterministically.

fn wake_after_silence(experimental: bool, last_sound: Option<Instant>, now: Instant) -> bool {
    !experimental || last_sound.is_none_or(|t|
        now.saturating_duration_since(t) >= Duration::from_millis(500))
}

const PLAYBACK_POLL: Duration = Duration::from_millis(120);

#[derive(Clone, Copy)]
struct AutoAttempt {
    passive: bool,
    started: Instant,
    saw_link: bool,
    retried: bool,
    device_unavailable: bool,
    bridge_recovered: bool,
}

impl AutoAttempt {
    fn new(passive: bool, started: Instant) -> Self {
        Self::start(passive, started, false)
    }

    fn start(passive: bool, started: Instant, retried: bool) -> Self {
        Self {
            passive,
            started,
            saw_link: false,
            retried,
            device_unavailable: false,
            bridge_recovered: false,
        }
    }

    fn retry(self, now: Instant, nearby: bool, audible: bool, exit: bool) -> Option<Self> {
        let recovered = self.device_unavailable && self.bridge_recovered;
        // Only a failed automatic connection may retry. Never fight a
        // deliberate handoff after AAP has already been established.
        if self.retried || !nearby || !(self.saw_link || audible || exit || recovered) {
            return None;
        }
        Some(Self { retried: true, ..Self::new(self.passive, now) })
    }

    // Give the ongoing classic Bluetooth page 100% of the 2.4 GHz radio (both
    // active playback-switch and passive case-exit preconnect; in-case lid
    // preconnect is retired so passive pages no longer need live BLE updates).
    fn needs_scan(self, now: Instant) -> bool {
        self.expired(now)
    }

    fn expired(self, now: Instant) -> bool {
        // A failed Windows page ended after ~5.2s on this adapter. Waiting
        // another 12s for AAP alone would mask the next real case exit.
        now.saturating_duration_since(self.started) >= Duration::from_millis(5500)
    }
}

/// Tunables for [`SwitchState`]. Production uses [`Default`]; tests override to
/// keep the clocks small and readable.
#[derive(Clone, Copy, Debug)]
struct SwitchConfig {
    /// Do not page the buds again within this long of an auto-switch (stops a
    /// stray pair of ticks from paging continuously while they are away).
    switch_cooldown: Duration,
    /// How recent the BLE `0x07` advert must be for its `awake` state to count.
    ble_awake_recent: Duration,
    /// Consecutive "really audible" ticks (~120 ms each) before we switch.
    audible_ticks: u32,
    /// Consecutive silent ticks that re-arm a disarmed switch (360 ms @ 120 ms).
    silent_ticks_rearm: u32,
}

impl Default for SwitchConfig {
    fn default() -> Self {
        Self {
            switch_cooldown: Duration::from_millis(800),
            ble_awake_recent: Duration::from_secs(180),
            audible_ticks: 2,
            silent_ticks_rearm: 3,
        }
    }
}

/// One playback sample of everything the decision needs. `Instant` rather than
/// `SystemTime` so tests can use a virtual monotonic clock.
#[derive(Clone, Copy, Debug)]
struct TickInput {
    connected: bool,
    connect_requested: bool,
    user_disconnected: bool,
    /// Strict: `audible || mic` — must be genuinely making sound / using the mic.
    playing_for_switch: bool,
    /// User toggle: pull AirPods to PC when audible playback starts (default `true`).
    playback_auto_switch: bool,
    ble_awake: Option<(Instant, bool)>,
    now: Instant,
}

/// Side effects the watcher applies to `Ctx` after a tick.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Decisions {
    /// Issue `audio_request(mac, true, "playback-switch")`.
    switch_to_pc: bool,
}

/// The playback watcher can request a connection, never a disconnect.
#[derive(Debug)]
struct SwitchState {
    cfg: SwitchConfig,
    /// Once we auto-switch we disarm until the PC has been silent for a while, so
    /// if the user deliberately moves the buds to the phone mid-playback we do not
    /// grab them straight back; only a *new* playback after a silence re-arms.
    switch_armed: bool,
    audible_streak: u32,
    silent_streak: u32,
    was_connected: bool,
    /// `None` = never switched (so the first switch is not blocked by cooldown).
    last_auto_switch: Option<Instant>,
}

impl SwitchState {
    fn new() -> Self {
        Self::with_config(SwitchConfig::default())
    }

    fn with_config(cfg: SwitchConfig) -> Self {
        Self {
            cfg,
            switch_armed: true,
            audible_streak: 0,
            silent_streak: 0,
            was_connected: false,
            last_auto_switch: None,
        }
    }

    /// Advance one playback tick and return the side effects to apply.
    fn tick(&mut self, i: &TickInput) -> Decisions {
        let mut d = Decisions::default();
        if i.connected {
            // Playback changes audio ownership only. Never release a Bluetooth link on silence.
            self.was_connected = true;
            self.audible_streak = 0;
            self.silent_streak = 0;
        } else {
            // ---- disconnected: watch for the PC starting to play ----
            if self.was_connected {
                self.was_connected = false;
                // If the PC was already silent when the phone took the buds, arm
                // immediately so the very next PC playback pulls them back without
                // another silence window. If the PC was *still* playing, disarm so we do
                // not fight a deliberate mid-playback switch to the phone.
                self.switch_armed = !i.playing_for_switch;
            }
            if !i.connect_requested && !i.user_disconnected && i.playback_auto_switch {
                if i.playing_for_switch {
                    self.audible_streak = self.audible_streak.saturating_add(1);
                    self.silent_streak = 0;
                } else {
                    self.audible_streak = 0;
                    self.silent_streak = self.silent_streak.saturating_add(1);
                }
                // A sustained silence re-arms the switch (so the NEXT playback can
                // grab the buds back, but a playback the user moved away from does
                // not).
                // A real return to the case also starts a new listening
                // session, even when the game never stops rendering.
                if self.silent_streak >= self.cfg.silent_ticks_rearm
                    || i.ble_awake.is_some_and(|(_, awake)| !awake)
                {
                    self.switch_armed = true;
                }
                let cooled = self
                    .last_auto_switch
                    .map_or(true, |t| i.now.saturating_duration_since(t) >= self.cfg.switch_cooldown);
                if self.switch_armed
                    && self.audible_streak >= self.cfg.audible_ticks
                    && cooled
                    && ble_awake_recently(i.ble_awake, i.now, self.cfg.ble_awake_recent)
                {
                    self.switch_armed = false;
                    self.last_auto_switch = Some(i.now);
                    d.switch_to_pc = true;
                }
            } else {
                // Connect already in flight, or the user asked to stay off — do not
                // accumulate streaks (they would fire the instant the gate lifts).
                self.audible_streak = 0;
                self.silent_streak = 0;
            }
        }
        d
    }
}

/// True only if the last BLE advert is recent enough AND said the buds are awake
/// (lid open or a bud out of the case). A cased pair, or a stale advert, must
/// never be paged — paging a pair that is not nearby just fails and cooldowns.
fn ble_awake_recently(ble_awake: Option<(Instant, bool)>, now: Instant, window: Duration) -> bool {
    match ble_awake {
        Some((t, awake)) => awake && now.saturating_duration_since(t) <= window,
        None => false,
    }
}

/// The non-experimental BLE path always requires local playback.
fn should_ble_auto_connect(
    pc_playing: bool,
    connected: bool,
    connect_requested: bool,
    user_disconnected: bool,
    awake: bool,
) -> bool {
    pc_playing && !connected && !connect_requested && !user_disconnected && awake
}

fn compatible_model(s: &Snapshot, advert: &le::ProximityData) -> bool {
    !matches!(s.model.as_str(), "A2083" | "A2084") || advert.model_id == 0x200e
}

// Before the first metadata packet, use the same model hint as the UI.
// Never insert that hint into the live snapshot as verified metadata.
fn last_model_hint() -> Option<String> {
    let text = std::fs::read_to_string(config_path()?.with_file_name("winui-settings.json")).ok()?;
    let json: serde_json::Value = serde_json::from_str(&text).ok()?;
    Some(json.get("LastModel")?.as_str()?.to_owned())
}

// Use identical eligibility checks for immediate and deferred connections.
// The detector still requires a full open-lid frame or a confirmed case exit.
fn observe_preconnect(
    pre: &mut preconnect::Preconnect,
    now: Instant,
    s: &Snapshot,
    advert: &le::ProximityData,
    silent: bool,
    pending: bool,
    manual: bool,
) -> bool {
    let eligible = may_preconnect(s, advert, silent, pending, manual);
    let waiting = matches!(s.bridge_state.as_str(), "starting" | "offline");
    pre.observe_for_bridge(now, advert, eligible, waiting)
}

/// Give iPhone's iCloud auto-connect a short head-start on case-exit before
/// Windows pages the AirPods silently. Paging on lid-open (`both_in_case=true`)
/// or at 0 ms on case-exit lets PC grab Slot #1 ahead of iPhone, whereas
/// waiting 1.2 s (+ Windows' ~0.8–1.1 s Classic page) lands PC's ACL safely
/// after iPhone (~0.8–1.2 s) while still catching AirPods' initial high-duty
/// Page Scan window.
const PRECONNECT_PHONE_HEAD_START: Duration = Duration::from_millis(1200);

fn may_preconnect(s: &Snapshot, advert: &le::ProximityData, silent: bool, pending: bool, manual: bool) -> bool {
    s.experimental_routing && s.playback_auto_switch && compatible_model(s, advert)
        && silent && !s.connected && !pending && !manual
}

/// Pure guard for the delayed case-exit preconnect timer. Only page after the
/// phone head-start if no newer action superseded `my_gen`, the PC is still
/// silent and disconnected, routing + bridge are ready, and the buds were
/// recently seen awake.
#[allow(clippy::too_many_arguments)]
fn should_fire_delayed_preconnect(
    my_gen: u64,
    current_gen: u64,
    connected: bool,
    os_connected: bool,
    experimental: bool,
    playback_auto_switch: bool,
    bridge_running: bool,
    connect_requested: bool,
    user_disconnected: bool,
    mic: bool,
    audible: bool,
    awake_recent: bool,
) -> bool {
    my_gen == current_gen
        && !connected
        && !os_connected
        && experimental
        && playback_auto_switch
        && bridge_running
        && !connect_requested
        && !user_disconnected
        && !mic
        && !audible
        && awake_recent
}

/// True only when BOTH earbuds were confirmed in the case before disconnect —
/// never when one bud was still worn (`InEar`/`OutOfEar`) while the other sat
/// in the case (Issue 03).
fn returned_to_case_on_disconnect(prev_status: [aap::EarStatus; 2], wear: u16) -> bool {
    let both_in_case = prev_status.iter().all(|s| *s == aap::EarStatus::InCase);
    let any_out = prev_status
        .iter()
        .any(|s| matches!(s, aap::EarStatus::InEar | aap::EarStatus::OutOfEar));
    both_in_case || (wear == output_route::CASE && !any_out)
}

// Keep the original mode until the bridge accepts a disconnect. Once it
// does, the newest setting owns the one outstanding reconnect, even if the
// receiver has already observed the link loss.
#[derive(Default)]
struct CodecSwitch {
    original: Option<bool>,
    restoring: bool,
}

impl CodecSwitch {
    fn queue(&mut self, previous: bool, connected: bool) {
        if connected && !self.restoring {
            self.original.get_or_insert(previous);
        }
    }

    fn needs_disconnect(&self, enabled: bool) -> bool {
        !self.restoring && self.original.is_some_and(|mode| mode != enabled)
    }

    fn finish_write(&mut self, disconnected: bool) {
        self.original = None;
        self.restoring |= disconnected;
    }
}

/// Guard for the delayed low-latency codec-switch reconnect: only proceed if
/// no newer toggle, disconnect, or connect superseded `my_gen` (Issue 06).
fn should_run_codec_reconnect(
    my_gen: u64,
    current_gen: u64,
    user_disconnected: bool,
    connect_requested: bool,
) -> bool {
    my_gen == current_gen && !user_disconnected && connect_requested
}

fn mac_connected_if_valid(mac: u64) -> bool {
    mac != 0 && bt::is_connected(mac)
}

/// Idempotently join the process MTA on the calling thread. BLE advertisement
/// callbacks can fire on arbitrary WinRT worker threads, and both the SMTC probe
/// (`media`) and the WASAPI session walk (`volume`) need COM on that thread.
fn ensure_com_on_this_thread() {
    use std::cell::Cell;
    thread_local! {
        static COM_READY: Cell<bool> = const { Cell::new(false) };
    }
    COM_READY.with(|ready| {
        if !ready.get() {
            volume::init();
            media::init();
            ready.set(true);
        }
    });
}

/// Filter raw 0x2E host entries for the UI `MultipointCard`: keep this PC and
/// any peer whose first flag byte is `0x02` (actively connected), hiding
/// known-but-disconnected (`0x00`) or transient-attempt (`0x01`) slots so the
/// UI accurately distinguishes single-host from true simultaneous dual-host.
fn visible_multipoint_hosts(devs: &[(u64, [u8; 2])], local_radios: &[u64]) -> Vec<(u64, [u8; 2])> {
    devs.iter()
        .copied()
        .filter(|(addr, flags)| flags[0] == 0x02 || local_radios.contains(addr))
        .collect()
}

/// Turn one AAP 0x2E entry into something the UI can show, trying the sources in
/// order of how much they can be trusted:
///
///   1. our own radios      — certain: this is the PC the user is looking at
///   2. paired to this PC   — Windows' own name + Class of Device (authoritative)
///   3. nothing             — say so, and show the address
///
/// A phone sharing the AirPods with us is normally NOT paired to this PC, so in
/// practice it lands on step 3 and shows as "Other device" with its address. That
/// is as far as the evidence goes; naming it "iPhone" would be invention.
fn describe_device(addr: u64, flags: [u8; 2], local_radios: &[u64]) -> ipc::ConnectedDevice {
    let b = addr.to_be_bytes();
    let address = format!(
        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        b[2], b[3], b[4], b[5], b[6], b[7]
    );
    if local_radios.contains(&addr) {
        return ipc::ConnectedDevice {
            address,
            is_this_pc: true,
            name: "This PC".into(),
            kind: "pc".into(),
        };
    }
    if let Some((name, cod)) = bt::paired_device(addr) {
        if !name.is_empty() {
            return ipc::ConnectedDevice {
                address,
                is_this_pc: false,
                kind: bt::kind_from_cod(cod).into(),
                name,
            };
        }
    }
    // Nothing else to go on. The 0x2E flag bytes look like state, not class (see
    // aap::flags_hex), so we do NOT guess a type from them — an iPhone labelled
    // "Computer" is worse than no label at all.
    let _ = flags;
    ipc::ConnectedDevice {
        address,
        is_this_pc: false,
        name: "Other device".into(),
        kind: "unknown".into(),
    }
}

/// What this host currently holds the audio route for. `media::is_playing()`
/// needs COM on the calling thread (run_receiver already did `media::init()`).
fn host_tier(ctx: &Ctx) -> Tier {
    if ctx.mic_on.load(Ordering::Relaxed) {
        Tier::Call
    } else if media::is_playing() || volume::any_render_audible() {
        // Two probes, because neither alone is enough: SMTC catches browsers and
        // media players (and keeps reporting through a brief device switch),
        // while the Core Audio session walk catches everything that just renders
        // — Teams, Discord, games — which is most of what you would be doing when
        // a phone notification steals the buds. `any_render_audible` (peak-filtered)
        // is used so a muted tab / idle app cannot claim tier 2 and win a reclaim.
        Tier::Playback
    } else {
        Tier::Background
    }
}

/// Ask the OS to connect/disconnect the audio, off-thread (the call blocks for
/// seconds) and serialized, so a stale request can never undo a newer one.
fn audio_request(mac: u64, connect: bool, why: &'static str) {
    audio_request_on_result(mac, connect, why, |_| {});
}

fn audio_request_on_result(
    mac: u64,
    connect: bool,
    why: &'static str,
    on_result: impl FnOnce(bool) + Send + 'static,
) {
    let verb = if connect { "connect" } else { "disconnect" };
    let request = bt::queue_audio(mac, connect);
    thread::spawn(move || match request() {
        // Always log the Win32 codes, not just the bool. Every one of these has
        // been logging `= false` with no way to tell why: 0 = ERROR_SUCCESS,
        // 5 = access denied (needs elevation), 1168 = not found, 1167 = device
        // not connected. The bool alone made the reclaim campaign undebuggable.
        Some(ok) => {
            let (a, b) = bt::last_service_codes();
            let ks = bt::last_ks_summary();
            log(&format!(
                "bt: {why} {verb} audio = {ok} (AudioSink={a} Handsfree={b}) ks_oneshot: {ks}"
            ));
            on_result(ok);
        }
        None => log(&format!("bt: {why} {verb} audio superseded by a newer request — skipped")),
    });
}

/// Ask `AirPodsBridgeService` to issue a real HCI_Disconnect (`0x0406`, reason `0x13`)
/// on the AirPods' classic Bluetooth ACL handle, off-thread so pipe I/O never stalls
/// the playback poller or command reader.
fn disconnect_acl_via_bridge(ctx: &Ctx, why: &'static str) {
    let bridge = ctx.bridge.clone();
    let mac = ctx.mac;
    thread::spawn(move || {
        let ok = bridge
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|svc| svc.disconnect_acl(mac));
        log(&format!("bridge: {why} HCI ACL disconnect sent = {ok}"));
    });
}

/// Compute `0x2C SetPeerAudioHold` mode for the bridge:
/// - `1`: peer currently owns dual-host routing (hold Windows' raw AVDTP START until AAP Claim).
/// - `2`: PC owns dual-host routing (stop holding future Windows STARTs without auto-starting).
/// - `0`: dual-host hold inactive (disconnected, single-host, auto-pull disabled, or mic active);
///        stop holding and immediately release any held Windows A2DP stream.
fn compute_peer_audio_hold_mode(
    connected: bool,
    experimental: bool,
    confirmed: bool,
    pull: bool,
    mic: bool,
    hold: bool,
) -> u8 {
    if !connected || !experimental || !confirmed || !pull || mic {
        0
    } else if hold {
        1
    } else {
        2
    }
}

/// Ask `AirPodsBridgeService` to wake a peer-suspended A2DP stream (`force_bounce = false`)
/// or transparently bounce an active A2DP stream (`force_bounce = true`, `SUSPEND -> START`)
/// off-thread so pipe I/O never stalls the 120 ms playback watcher or AAP reader.
fn restart_a2dp_via_bridge(ctx: &Ctx, why: &'static str, force_bounce: bool) {
    restart_a2dp_via_bridge_delayed(ctx, why, force_bounce, Duration::ZERO);
}

fn restart_a2dp_via_bridge_delayed(
    ctx: &Ctx,
    why: &'static str,
    force_bounce: bool,
    delay: Duration,
) {
    let bridge = ctx.bridge.clone();
    let mac = ctx.mac;
    thread::spawn(move || {
        if !delay.is_zero() {
            thread::sleep(delay);
        }
        let ok = bridge
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|svc| svc.restart_a2dp(mac, force_bounce));
        log(&format!("bridge: {why} A2DP restart (bounce={force_bounce}) sent = {ok}"));
    });
}

/// Don't fight for the buds again within this long of the last campaign.
const RECLAIM_COOLDOWN: Duration = Duration::from_secs(60);

/// Waits before each reclaim attempt, ~39 s in total.
///
/// The first version gave up after three tries over 10 s and that was measurably
/// too impatient: in the 2026-08-31 Teams capture the campaign gave up at
/// 12:42:49 and the AAP session came back at 12:42:52 — three seconds late, so
/// the one moment we could have acted was the one we had just stopped watching.
/// A phone notification returns the buds in seconds; a real call on the phone
/// keeps them, and that case is ended by the tier re-check inside the loop
/// rather than by a short deadline.
const RECLAIM_BACKOFF_MS: [u64; 8] = [1_000, 2_000, 3_000, 4_000, 5_000, 6_000, 8_000, 10_000];

/// Force Windows to tear down and rebuild the audio link: disable the AirPods'
/// audio services, then re-enable them.
///
/// This is, exactly, what the user does by hand — Disconnect then Connect — and
/// by their account it is the ONLY thing that reliably brings the sound back
/// after a phone takes the buds: "em que perco o audio tenho que desligar e
/// voltar a ligar, mesmo em chamada, que nao recupera".
///
/// Reconnecting the AAP session is not enough. Windows keeps the device, the
/// endpoint and the profile all nominally healthy while the audio plays
/// elsewhere, so it has no reason to rebuild the stream on its own; the buds
/// come back attached but silent.
///
/// Timing is everything here. `BluetoothSetServiceState` needs the device to be
/// CONNECTED: across the 2026-08-31 logs it returned ERROR_SUCCESS on every call
/// made while the AirPods were attached and ERROR_INVALID_PARAMETER (87) on every
/// call made while they were away. So this must run after the link is back, never
/// during the handover — which is why it hangs off the handshake rather than off
/// the loss.
///
/// This is what the retired `a2dp::reset()` really did; it was dropped because
/// the churn wedged the driver into Code 38, which we now both understand and
/// recover from automatically.
fn force_audio_rebuild(mac: u64) {
    // 1) KSPROPERTY_ONESHOT_DISCONNECT: cleanly drop the audio link without
    //    unregistering the A2DP/HFP services.
    let _ = bt::request_audio(mac, false);
    log(&format!(
        "reclaim: forced rebuild — disconnect ks_oneshot: {}",
        bt::last_ks_summary()
    ));
    // 2) Let the link settle, then KSPROPERTY_ONESHOT_RECONNECT + sync Stereo-Lock.
    thread::sleep(Duration::from_millis(800));
    let _ = bt::request_audio(mac, true);
    let (a, b) = bt::last_service_codes();
    log(&format!(
        "reclaim: forced rebuild — reconnect ks_oneshot: {} (AudioSink={a} Handsfree={b})",
        bt::last_ks_summary()
    ));
}

/// Reclaim the audio route after a lower-tier event on another device took the
/// AirPods away from a tier-1/2 session here. Runs on its own thread; leaves
/// `connect_requested` set while it works so the AAP session re-opens the moment
/// the link is back, and clears it if the campaign gives up.
fn spawn_reclaim(ctx: &Ctx, tier: Tier) {
    if ctx.reclaiming.swap(true, Ordering::SeqCst) {
        return; // a campaign is already running
    }
    log(&format!("reclaim: host held tier {} — reclaiming the audio route", tier.label()));
    let ctx = ctx.clone();
    thread::spawn(move || {
        media::init(); // is_playing() needs COM on this thread too
        let mut won = false;
        for (i, wait) in RECLAIM_BACKOFF_MS.iter().enumerate() {
            thread::sleep(Duration::from_millis(*wait));
            // The user pressed Disconnect, or the connect loop gave up.
            if !ctx.connect_requested.load(Ordering::Relaxed) {
                log("reclaim: no longer requested — standing down");
                break;
            }
            // Re-check the tier: if the call ended or the playback stopped while we
            // waited, we have nothing left to defend and asking for the buds would
            // be a steal. This, not a deadline, is what ends a campaign against a
            // phone that legitimately owns them.
            if !host_tier(&ctx).defends_audio() {
                log("reclaim: host dropped to tier 3/background — standing down");
                break;
            }
            if bt::is_connected(ctx.mac) {
                // The link is back. The rebuild itself is done off the handshake
                // (see `audio_rebuild_pending`), so that it happens on EVERY
                // recovery — including the ones where nothing was playing at the
                // time and no campaign ever ran. Toggling here too would just
                // double the dropout.
                log("reclaim: link back — audio rebuild will follow the handshake");
                won = true;
                break;
            }
            // Deliberately NOT calling set_audio_connected here.
            //
            // `BluetoothSetServiceState` needs the device to be connected: across
            // the 2026-08-31 logs it returned ERROR_SUCCESS every time the AirPods
            // were attached (13:39:04, 13:39:10, 14:06:50, 14:06:56) and
            // ERROR_INVALID_PARAMETER (87) every time they were not (12:54, 13:02,
            // 14:01, 14:03, 14:36, 14:37). The old campaign called it only while
            // they were away with the phone — the one moment it cannot work — which
            // is why every attempt logged `= false` and nothing was ever reclaimed.
            //
            // So we wait instead. The work happens above, once `is_connected` turns
            // true: A2DP comes back on its own, and a call gets force_audio_rebuild.
            log(&format!(
                "reclaim: attempt {} — AirPods still away, waiting for the link",
                i + 1
            ));
        }
        if won {
            log("reclaim: audio route restored");
            ctx.overlay("Audio restored");
        } else {
            // Give the buds up: the phone kept them (its own tier 1), so stop
            // asking. The BLE watcher re-arms on their next appearance.
            log("reclaim: gave up — the other device keeps the AirPods");
            ctx.connect_requested.store(false, Ordering::Relaxed);
        }
        *ctx.last_reclaim.lock().unwrap() = Some(Instant::now());
        ctx.reclaiming.store(false, Ordering::SeqCst);
    });
}

/// Enable/disable the hi-res mic stream (manual path).
fn set_mic(ctx: &Ctx, on: bool) {
    let was = ctx.mic_on.swap(on, Ordering::Relaxed);
    if on && !was {
        if let Some(drv) = ctx.driver_cell.lock().unwrap().clone() {
            let _ = drv.send(&aap::START_AUDIO);
        }
        ctx.overlay("Using the AirPods microphone");
    } else if !on && was {
        // Deliberately NOT sending STOP_AUDIO — see the note below. Clearing
        // `mic_on` is enough: the receive loop stops decoding the 0x58 uplink and
        // the virtual mic goes silent, which is what "off" means to the user. The
        // buds keep the uplink armed until the session ends, and that is the point.
        //
        // No A2DP restore either. A btvs capture (trace/audio/audio-1.pcapng, 244 s) showed
        // every AVDTP SET_CONFIGURATION is identical SBC 44.1 kHz **JointStereo**, with
        // zero RECONFIGURE and no SCO/HFP anywhere — the hi-res uplink never degrades
        // playback to mono, so there is nothing to restore. Worse, a2dp::reset() is a
        // BluetoothSetServiceState disable/enable: in that same capture the AAP channel
        // (PSM 0x1001) opened once, went silent, and was never rebuilt while A2DP was
        // torn down and re-set-up five times — the churn that bricks the driver into
        // Code 38. Dropping it also removes a ~2.65 s audio dropout on every release.
        //
        // WHY STOP_AUDIO IS GONE (measured 2026-08-30, live over the l2cap-tx pipe):
        // sending it is what breaks playback to a single side. Leaving mic mode puts
        // the buds in a state where only one bud renders; it self-heals after minutes.
        // Re-sending START_AUDIO restores stereo INSTANTLY, which proves mic mode
        // itself is fine and only the exit is broken. This is also what a2dp::reset()
        // was really "curing": it rebuilt the audio link right after the bad exit, at
        // the cost of killing the AAP channel and bricking the driver into Code 38.
        // So we never leave mic mode mid-session. The uplink stays armed until the
        // session ends (a disconnect resets the buds anyway).
        //
        // No overlay here either: nothing is "released", so announcing it was both
        // wrong and noise. Going quiet is the honest signal.
    }
    ctx.push_state();
}

// ---- HR retry constants (mirror the Android HeartRateMonitor companion) ----
/// Wait this long for a decoded reading before re-enabling. Android uses 8 s, but
/// the decoder now drops the PPG warm-up (confidence < 0x80), and the first locked
/// sample lands ~6-8 s after the start — 12 s avoids re-enabling mid-warm-up.
const HR_FIRST_SAMPLE_TIMEOUT_MS: u64 = 12_000;
/// Gap after HRM_STATE before the stream start (Android's START_COMMAND_DELAY).
const HR_START_COMMAND_DELAY_MS: u64 = 120;

/// Sequence number for sensor stream control frames. iOS increments this per
/// frame; whether the AirPods validate it is untested, so we count up too. Kept
/// above 127 so it always encodes as the two-byte varint the captures show, and
/// masked to 14 bits so it never overflows that encoding.
static HR_SEQ: AtomicU16 = AtomicU16::new(0);

fn next_hr_seq() -> u16 {
    let n = HR_SEQ.fetch_add(1, Ordering::Relaxed);
    128 + (n % (16_384 - 128))
}
/// Backoff between attempts, indexed by attempt number (last value repeats).
const HR_RETRY_BACKOFF_MS: [u64; 3] = [500, 1_000, 2_000];
/// Consecutive enable attempts (each an ~8 s sample wait) with no reading before we
/// give up. We do NOT rebuild / reconnect the L2CAP channel to "try again": on this
/// firmware the buds only ever ACK service 19 and never stream, so reconnecting is
/// pointless churn (it just re-opens the audio link). The user toggles HR off/on to
/// retry.
const HR_MAX_ATTEMPTS: u32 = 4;

/// How one retry campaign ended.
enum HrOutcome {
    /// The stream came up — a real sample was decoded; run_receiver keeps decoding.
    Live,
    /// The user turned HR off mid-campaign (`hr_on` went false).
    Stopped,
    /// The transport was lost (no driver), or the enable retries were exhausted with
    /// only ACKs — give up; re-arms on the next connect / HR re-toggle.
    GiveUp,
}

/// Enable/disable AirPods Pro 3 heart-rate monitoring. On → spawn a retry thread
/// that re-sends the RTBuddy AACP 1.3 enable sequence until the first sample
/// arrives (the stream almost never starts on the first attempt). Off → send the
/// STOP frame, clear the reading, and let the retry thread notice `hr_on` and
/// exit. The decoder itself is driven in `run_receiver` off `hr_on`.
fn set_heart_rate(ctx: &Ctx, on: bool) {
    let was = ctx.hr_on.swap(on, Ordering::Relaxed);
    let has_driver = ctx.driver_cell.lock().unwrap().is_some();
    log(&format!(
        "HR: set on={on} was={was} driver={}",
        if has_driver { "connected" } else { "NONE(no session yet)" }
    ));
    if on && !was {
        spawn_hr_retry(ctx);
        ctx.overlay("Heart rate monitoring on");
    } else if !on && was {
        if let Some(drv) = ctx.driver_cell.lock().unwrap().clone() {
            // Stop = interval 0 on both services (matching the start).
            let s = next_hr_seq() as u8;
            let _ = drv.send(&aap::hr_stream(s, aap::STREAM_HEART_RATE, 0));
            let _ = drv.send(&aap::hr_stream(s.wrapping_add(1), aap::STREAM_HEART_RATE_LEGACY, 0));
        }
        ctx.state.lock().unwrap().heart_rate = None;
        ctx.hr_db.end_session();
        ctx.overlay("Heart rate monitoring off");
        // Any running retry thread observes hr_on=false on its next poll and exits.
    }
    ctx.push_state();
}

/// Start the HR retry campaign on its own thread — so the ~1 s of init sleeps and
/// the up-to-8 s sample waits never block the command reader or the recv loop.
/// Guarded by `hr_retrying` so two campaigns can't run over the one driver.
fn spawn_hr_retry(ctx: &Ctx) {
    // One-thread guard: bail if a campaign is already live.
    if ctx.hr_retrying.swap(true, Ordering::SeqCst) {
        return;
    }
    let ctx = ctx.clone();
    thread::spawn(move || {
        // Loop only to cover a rapid off→on that lost its spawn to the guard: a
        // campaign that Stopped (user off) re-runs iff hr_on is true again.
        loop {
            match hr_retry_campaign(&ctx) {
                HrOutcome::Live | HrOutcome::GiveUp => break,
                HrOutcome::Stopped => {
                    if !ctx.hr_on.load(Ordering::Relaxed) {
                        break;
                    }
                }
            }
        }
        ctx.hr_retrying.store(false, Ordering::SeqCst);
    });
}

/// Keep re-sending the enable sequence and waiting for a REAL heart-rate reading,
/// mirroring the Android HeartRateMonitor loop. One attempt = full enable + up to
/// FIRST_SAMPLE_TIMEOUT waiting for a *decoded reading*. Mere ACKs / a live-but-empty
/// stream do NOT end the campaign: the buds ACK a start they will never serve (e.g.
/// when the AAP channel's MTU is too small for the HR descriptor — see the driver's
/// L2cap.c). Plain re-enable retries repeat over the SAME channel, up to
/// HR_MAX_ATTEMPTS, then give up — we never rebuild/reconnect the L2CAP channel,
/// because the audio + mic links ride it and must not be collapsed for an optional
/// feature. Runs until a reading lands, the user turns HR off, or the attempts are spent.
fn hr_retry_campaign(ctx: &Ctx) -> HrOutcome {
    let mut attempt: u32 = 0;
    while ctx.hr_on.load(Ordering::Relaxed) {
        ctx.hr_got_sample.store(false, Ordering::Relaxed);
        ctx.hr_stream_live.store(false, Ordering::Relaxed);
        let drv = match ctx.driver_cell.lock().unwrap().clone() {
            Some(d) => d,
            None => {
                log("HR: no driver — retry aborted (re-arms on reconnect)");
                return HrOutcome::GiveUp;
            }
        };
        // (No "stop head tracking" first any more: the service it stopped, 0x0E, is the
        // ACTIVITY classifier, not head tracking, and heart rate streams fine next to
        // running motion services.)
        // AACP 1.3 session init (connect0/caps0/connect4/caps4), re-sent every attempt
        // so each retry re-establishes the session before the enable.
        let init: [(&[u8], u64); 4] = [
            (&aap::HR_CONNECT_SERVICE_0, 180),
            (&aap::HR_CAPABILITIES_SERVICE_0, 220),
            (&aap::HR_CONNECT_SERVICE_4, 180),
            (&aap::HR_CAPABILITIES_SERVICE_4, 220),
        ];
        for (pkt, delay) in init {
            if !ctx.hr_on.load(Ordering::Relaxed) {
                return HrOutcome::Stopped;
            }
            let _ = drv.send(pkt);
            thread::sleep(Duration::from_millis(delay));
        }
        // Enable + start, faithfully reproducing the working Android sequence
        // (upstream PR #702): switch on the PPG engine with HRM_STATE (control 0x30),
        // then start the 1 Hz heart-rate stream (service 19). The earlier
        // `request_all_descriptors` guess is dropped (Android doesn't send it and it
        // never helped); the 0x10 DEVMOTION6 stream is unrelated to HR and dropped.
        let _ = drv.send(&aap::HR_ENABLE);
        thread::sleep(Duration::from_millis(HR_START_COMMAND_DELAY_MS));
        // The HR "set interval" service differs by firmware (8*: 19; 9*: 84) and
        // thibaup saw it vary — so set the 1 Hz interval on BOTH 84 and 19; the buds
        // ignore the wrong one, and the decoder catches the reports on 19/20/84.
        let s = next_hr_seq() as u8;
        let _ = drv.send(&aap::hr_stream(s, aap::STREAM_HEART_RATE, aap::PERIOD_HEART_RATE_US)); // 84
        thread::sleep(Duration::from_millis(120));
        let _ = drv.send(&aap::hr_stream(
            s.wrapping_add(1),
            aap::STREAM_HEART_RATE_LEGACY,
            aap::PERIOD_HEART_RATE_US,
        )); // 19

        // Wait up to FIRST_SAMPLE_TIMEOUT for a REAL decoded reading. ACKs / a
        // live-but-empty stream are ignored on purpose — they are exactly the state
        // we are trying to get past.
        let wait_until = Instant::now() + Duration::from_millis(HR_FIRST_SAMPLE_TIMEOUT_MS);
        while Instant::now() < wait_until {
            if !ctx.hr_on.load(Ordering::Relaxed) {
                return HrOutcome::Stopped;
            }
            if ctx.hr_got_sample.load(Ordering::Relaxed) {
                log("HR: stream live (reading decoded) — retries done");
                return HrOutcome::Live;
            }
            thread::sleep(Duration::from_millis(200));
        }

        attempt += 1;
        let streaming = ctx.hr_stream_live.load(Ordering::Relaxed);
        log(&format!(
            "HR retry: attempt={attempt} — no reading in {}s (stream_frames={streaming})",
            HR_FIRST_SAMPLE_TIMEOUT_MS / 1000
        ));
        // No reading after this attempt. Do NOT rebuild / reconnect the L2CAP channel:
        // that just re-opens the audio link for an optional feature. Give up after
        // HR_MAX_ATTEMPTS; the user toggles HR off/on to retry.
        if attempt >= HR_MAX_ATTEMPTS {
            log("HR: no reading after the enable retries (ACKs only) — giving up; \
                 toggle HR off/on to retry");
            ctx.overlay("Heart rate unavailable");
            return HrOutcome::GiveUp;
        }
        let backoff = HR_RETRY_BACKOFF_MS[(attempt as usize - 1).min(HR_RETRY_BACKOFF_MS.len() - 1)];
        let nap_until = Instant::now() + Duration::from_millis(backoff);
        while Instant::now() < nap_until && ctx.hr_on.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(100));
        }
    }
    HrOutcome::Stopped
}

fn apply_command(ctx: &Ctx, cmd: Command) {
    log(&format!("cmd received: {cmd:?}"));
    match cmd {
        Command::Hello { .. } | Command::GetState => ctx.push_state(),
        Command::SetAnc { mode } => {
            if (1..=4).contains(&mode) {
                // Remember the target so run_receiver can ignore transitional
                // echoes (the buds briefly report Off when switching quickly), and
                // reflect the click immediately so the UI feels instant.
                *ctx.anc_cmd.lock().unwrap() = Some((mode, Instant::now()));
                ctx.state.lock().unwrap().anc = mode;
                ctx.push_state();
                if let Some(drv) = ctx.driver_cell.lock().unwrap().clone() {
                    match drv.send(&aap::anc_command(mode)) {
                        Ok(n) => log(&format!("SetAnc: sent mode {mode} — {n} bytes written")),
                        Err(e) => log(&format!("SetAnc: send FAILED (mode {mode}) — {e}")),
                    }
                } else {
                    log(&format!("SetAnc: no driver session — mode {mode} not sent"));
                }
            }
        }
        Command::SetMicMode { auto, manual } => {
            ctx.auto_mode.store(auto, Ordering::Relaxed);
            if !auto {
                set_mic(ctx, manual);
            } else {
                ctx.push_state();
            }
        }
        Command::SetStereoLock { enabled } => {
            // Persist + apply. Turning it on re-asserts the audio services so the
            // Hands-Free profile is dropped right away; turning it off re-enables
            // Hands-Free. Only meaningful while the buds are attached.
            ctx.stereo_lock.store(enabled, Ordering::Relaxed);
            bt::set_stereo_lock(enabled);
            save_stereo_lock(enabled);
            ctx.state.lock().unwrap().stereo_lock = enabled;
            log(&format!("cmd: stereo-lock = {enabled}"));
            audio_request(ctx.mac, true, "stereo-lock");
            // Re-sync bridge shared-routing gateway state once Windows applies the HFP registry change.
            let ctx2 = ctx.clone();
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(600));
                ctx2.sync_routing_control();
            });
            ctx.push_state();
            ctx.overlay(if enabled {
                "Stereo lock on — Hands-Free disabled"
            } else {
                "Stereo lock off — Hands-Free enabled"
            });
        }
        Command::SetPlaybackAutoSwitch { enabled } => {
            ctx.playback_auto_switch.store(enabled, Ordering::Relaxed);
            if !enabled {
                ctx.cancel_delayed_preconnect(false);
                ctx.preconnect.lock().unwrap().clear_unavailable();
            }
            save_playback_auto_switch(enabled);
            ctx.state.lock().unwrap().playback_auto_switch = enabled;
            log(&format!("cmd: playback-auto-switch = {enabled}"));
            ctx.sync_peer_audio_hold();
            ctx.push_state();
        }
        Command::SetExperimentalRouting { enabled } => {
            ctx.routing_sdp_gen.fetch_add(1, Ordering::SeqCst);
            let mut slot = ctx.routing.lock().unwrap();
            let result = match (enabled, slot.as_mut()) {
                (true, None) => smart_routing::Router::new().map(|mut r| {
                    if ctx.state.lock().unwrap().connected {
                        if let Some(drv) = ctx.driver_cell.lock().unwrap().clone() {
                            r.open(&drv, false);
                        }
                    }
                    *slot = Some(r);
                }),
                (false, Some(r)) => r.registration.remove().map(|_| *slot = None),
                _ => Ok(()),
            };
            if let Err(e) = result {
                log(&format!("routing: SDP change failed: {e}"));
                ctx.overlay("Bluetooth routing change failed. See daemon.log");
            } else {
                ctx.experimental_routing_wanted.store(enabled, Ordering::SeqCst);
                update_config_json(|obj| {
                    obj.insert("experimental_routing".into(), enabled.into());
                });
                ctx.state.lock().unwrap().experimental_routing = enabled;
                if !enabled {
                    ctx.cancel_delayed_preconnect(false);
                    ctx.preconnect.lock().unwrap().clear_unavailable();
                }
                log(&format!("routing: SDP enabled={enabled}"));
            }
            drop(slot);
            ctx.sync_routing_control();
            ctx.sync_peer_audio_hold();
            ctx.push_state();
        }
        Command::SetEarDetection { enabled } => {
            ctx.ear_detection_enabled.store(enabled, Ordering::Relaxed);
            save_ear_detection(enabled);
            ctx.state.lock().unwrap().ear_detection_enabled = enabled;
            log(&format!("cmd: ear-detection = {enabled}"));
            ctx.push_state();
        }
        Command::SetLowLatency { enabled } => {
            let mac = ctx.mac;
            let (my_gen, changing, linked, changed) = {
                let mut switch = ctx.codec_switch.lock().unwrap();
                let my_gen = ctx.low_latency_gen.fetch_add(1, Ordering::SeqCst) + 1;
                let previous = ctx.low_latency_mode.swap(enabled, Ordering::Relaxed);
                let mut s = ctx.state.lock().unwrap();
                s.low_latency_mode = enabled;
                switch.queue(previous, s.connected && s.bridge_state == "running" && mac != 0);
                (my_gen, switch.needs_disconnect(enabled) || switch.restoring, s.connected, previous != enabled)
            };
            save_low_latency(enabled);
            ctx.push_state();
            log(&format!("cmd: low-latency = {enabled} (gen={my_gen}, connected={linked})"));
            if changing {
                ctx.overlay(if enabled {
                    "Low-latency mode (SBC) — reconnecting…"
                } else {
                    "High-quality mode (AAC) — reconnecting…"
                });
            } else if changed && (linked || mac_connected_if_valid(mac)) {
                ctx.overlay(if enabled {
                    "Low-latency mode (SBC) — reconnect to apply"
                } else {
                    "High-quality mode (AAC) — reconnect to apply"
                });
            }
            let ctx2 = ctx.clone();
            thread::spawn(move || {
                // Coalesce a quick double-toggle before disrupting a live stream.
                if changing {
                    thread::sleep(Duration::from_millis(200));
                }
                // Serialize mode writes, check generation *after* acquiring the
                // bridge, and leave the driver and snapshot to the receiver.
                {
                    let bridge = ctx2.bridge.lock().unwrap();
                    // A manual action cancels reconnecting, but the bridge
                    // must still receive the latest persisted preference.
                    if ctx2.low_latency_mode.load(Ordering::Acquire) != enabled {
                        return;
                    }
                    let sent = bridge.as_ref().is_some_and(|svc| svc.set_low_latency(enabled));
                    log(&format!("bridge: set_low_latency({enabled}) = {sent}"));
                    let mut switch = ctx2.codec_switch.lock().unwrap();
                    if ctx2.low_latency_gen.load(Ordering::SeqCst) != my_gen {
                        return;
                    }
                    let disconnect = sent && switch.needs_disconnect(enabled)
                        && ctx2.connect_requested.load(Ordering::Acquire)
                        && !ctx2.user_disconnected.load(Ordering::Acquire)
                        && ctx2.state.lock().unwrap().connected;
                    let disc = disconnect && bridge.as_ref().is_some_and(|svc| svc.disconnect_acl(mac));
                    switch.finish_write(disc);
                    if disconnect {
                        log(&format!("bridge: codec-switch HCI ACL disconnect sent = {disc}"));
                    }
                    if !switch.restoring {
                        return;
                    }
                }
                thread::sleep(Duration::from_millis(1500));
                let mut switch = ctx2.codec_switch.lock().unwrap();
                if ctx2.low_latency_gen.load(Ordering::SeqCst) != my_gen {
                    return; // A newer toggle inherits the reconnect.
                }
                if std::mem::take(&mut switch.restoring) && should_run_codec_reconnect(
                    my_gen,
                    ctx2.low_latency_gen.load(Ordering::SeqCst),
                    ctx2.user_disconnected.load(Ordering::Acquire),
                    ctx2.connect_requested.load(Ordering::Acquire),
                ) {
                    audio_request(mac, true, "codec-switch");
                }
            });
        }
        Command::RetryBridge => {
            // Nudge AirPodsBridge.Service to re-establish its native/AAP link.
            log("cmd: retry bridge");
            if let Some(b) = ctx.bridge.lock().unwrap().as_ref() {
                b.retry();
            }
            ctx.state.lock().unwrap().bridge_state = "starting".into();
            ctx.push_state();
            ctx.overlay("Retrying the AirPods bridge…");
        }
        Command::SetFeature { feature, on } => {
            if let Some(drv) = ctx.driver_cell.lock().unwrap().clone() {
                let _ = drv.send(&aap::feature_command(feature, on));
            }
            // Turning CA off mid-duck: no end event will arrive, so restore the
            // pre-duck volume now instead of leaving it stuck low.
            if feature == ipc::feature::CONVERSATIONAL_AWARENESS && !on {
                ctx.conv_duck.lock().unwrap().restore();
            }
            // Optimistic: reflect the toggle immediately; the AirPods echo a
            // status which run_receiver uses to correct it if it differs.
            {
                let mut s = ctx.state.lock().unwrap();
                match feature {
                    ipc::feature::CONVERSATIONAL_AWARENESS => s.conversational_awareness = on,
                    ipc::feature::ADAPTIVE_VOLUME => s.adaptive_volume = on,
                    ipc::feature::ALLOW_OFF => {
                        s.allow_off = on;
                        save_allow_off(on);
                    }
                    _ => {}
                }
            }
            ctx.push_state();
        }
        Command::SetControl { id, value } => {
            if let Some(drv) = ctx.driver_cell.lock().unwrap().clone() {
                let _ = drv.send(&aap::control_command(id, value));
            }
        }
        Command::StepVolume { delta } => {
            volume::step(delta);
            ctx.sync_volume();
        }
        Command::SetVolume { percent } => {
            volume::set(percent.min(100));
            ctx.sync_volume();
        }
        Command::ToggleMute => {
            volume::toggle_mute();
            ctx.sync_volume();
        }
        Command::SetHeartRate { on } => set_heart_rate(ctx, on),
        Command::SetHearingAid {
            on,
            left_eq,
            right_eq,
            amplification,
            balance,
            tone,
            conversation_boost,
            ambient_noise_reduction,
            own_voice,
        } => {
            // Runs on its own thread — hearing::apply has ~1.3 s of enable settle
            // sleeps + ATT round-trips and must not block the command pump. Stamp a
            // generation first: a burst of commands (one per audiogram box) collapses
            // to just the latest, so the rest bail before hammering the driver.
            let gen = hearing::next_gen();
            if let Some(drv) = ctx.driver_cell.lock().unwrap().clone() {
                let ctx2 = ctx.clone();
                thread::spawn(move || {
                    match hearing::apply(
                        &drv, gen, on, &left_eq, &right_eq, amplification, balance, tone,
                        conversation_boost, ambient_noise_reduction, own_voice,
                    ) {
                        Ok(s) => {
                            log(&s);
                            ctx2.overlay(if on { "Hearing aid on" } else { "Hearing aid off" });
                        }
                        Err(e) => log(&format!("hearing aid FAILED: {e}")),
                    }
                });
            }
        }
        Command::Connect => {
            ctx.cancel_codec_switch();
            ctx.cancel_delayed_preconnect(false);
            ctx.auto_attempt.lock().unwrap().take();
            ctx.preconnect.lock().unwrap().clear_unavailable();
            // The user accepted the prompt — let the session start, and ask the OS
            // to (re)connect the audio in case the device was BT-disconnected.
            ctx.connect_requested.store(true, Ordering::Relaxed);
            ctx.user_disconnected.store(false, Ordering::Relaxed);
            audio_request(ctx.mac, true, "user");
        }
        Command::RebuildAudio => {
            // Deliberately does NOT touch the AAP session: in the failure this
            // exists for, the session is perfectly healthy and rebuilding it is
            // both useless and disruptive. Only the audio services are toggled.
            log("cmd: rebuild audio route (user)");
            ctx.overlay("Rebuilding the audio route…");
            let mac = ctx.mac;
            thread::spawn(move || force_audio_rebuild(mac));
        }
        Command::RepairConnection => {
            // Force a clean reconnect: make sure the session is requested (in case we
            // were waiting on a prompt) and ask run_receiver to drop + reopen the
            // driver so a wedged / desynced link gets a fresh AAP session + ATT
            // channel. Also nudge the OS to (re)connect audio.
            // Debounce: each repair drops and reopens the exclusive driver handle.
            // Clicking it three times in two seconds (the log shows exactly that)
            // churns the devnode until it sticks in Code 38 and every later open
            // fails — the "driver in an error state" the user ends up in.
            {
                const REPAIR_DEBOUNCE: Duration = Duration::from_secs(5);
                let mut last = ctx.last_repair.lock().unwrap();
                if last.is_some_and(|t| t.elapsed() < REPAIR_DEBOUNCE) {
                    log("cmd: repair connection — ignored (one is already in flight)");
                    return;
                }
                *last = Some(Instant::now());
            }
            log("cmd: repair connection — forcing a clean reconnect");
            ctx.cancel_codec_switch();
            ctx.cancel_delayed_preconnect(false);
            ctx.auto_attempt.lock().unwrap().take();
            ctx.preconnect.lock().unwrap().clear_unavailable();
            ctx.connect_requested.store(true, Ordering::Relaxed);
            ctx.user_disconnected.store(false, Ordering::Relaxed);
            ctx.wants_reconnect.store(true, Ordering::Relaxed);
            audio_request(ctx.mac, true, "repair");
        }
        Command::Disconnect => {
            // Real disconnect: drop the control session AND ask the OS to
            // disconnect the audio (toggle the A2DP/HFP services off). Never
            // auto-reconnect on our own (a prompt is required).
            ctx.cancel_codec_switch();
            ctx.cancel_delayed_preconnect(false);
            ctx.user_disconnected.store(true, Ordering::Release);
            ctx.auto_attempt.lock().unwrap().take();
            ctx.preconnect.lock().unwrap().clear_unavailable();
            ctx.connect_requested.store(false, Ordering::Relaxed);
            // The scanner was stopped during playback. That gap does not
            // count as an absence after the user chose to disconnect.
            *ctx.ble_awake.lock().unwrap() = Some((Instant::now(), false));
            ctx.hr_db.end_session();
            ctx.state.lock().unwrap().connected = false;
            *ctx.driver_cell.lock().unwrap() = None;
            ctx.sync_peer_audio_hold();
            ctx.push_state();
            ctx.overlay("Disconnected");
            disconnect_acl_via_bridge(ctx, "user");
            audio_request(ctx.mac, false, "user");
        }
        Command::SetName { name } => {
            if !name.is_empty() && name.len() <= 64 {
                if let Some(drv) = ctx.driver_cell.lock().unwrap().clone() {
                    let _ = drv.send(&aap::build_rename(&name));
                }
                // Update our name optimistically so the UI keeps the new name
                // (the AirPods apply it; the OS's cached BT name may need re-pair).
                *ctx.dev_name.lock().unwrap() = name.clone();
                ctx.push_state();
                ctx.overlay(&format!("Renamed to “{name}”"));
            }
        }
        Command::Shutdown => {
            // Release the exclusive AAP driver handle BEFORE exiting so the kernel
            // devnode doesn't stick in Code 38 (CM_PROB_DRIVER_FAILED_PRIOR_UNLOAD)
            // for the next daemon. `exit(0)` skips destructors, so close it
            // explicitly here — this runs the driver's channel teardown, which the
            // OS-on-exit handle close does not do reliably.
            if let Some(drv) = ctx.driver_cell.lock().unwrap().clone() {
                log("shutdown: releasing AAP driver handle");
                drv.close_now();
            }
            std::process::exit(0);
        }
    }
}

/// Arrival timing of the 0x58 mic uplink, summarised to the log every 30 s.
#[derive(Default)]
struct MicStats {
    window_start: Option<Instant>,
    last: Option<Instant>,
    packets: u32,
    aus: u32,
    samples: usize,
    gaps_ms: Vec<f64>,
}

impl MicStats {
    fn packet(&mut self, aus: u32, samples: usize) {
        let now = Instant::now();
        if let Some(prev) = self.last {
            self.gaps_ms.push(now.duration_since(prev).as_secs_f64() * 1000.0);
        }
        self.last = Some(now);
        let start = *self.window_start.get_or_insert(now);
        self.packets += 1;
        self.aus += aus;
        self.samples += samples;
        let secs = now.duration_since(start).as_secs_f64();
        if secs < 30.0 {
            return;
        }
        let mut g = std::mem::take(&mut self.gaps_ms);
        g.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let pct = |p: f64| g.get(((g.len() as f64 - 1.0) * p) as usize).copied().unwrap_or(0.0);
        let over = |ms: f64| g.iter().filter(|&&x| x > ms).count();
        log(&format!(
            "mic stats: {:.1}s pkts={} aus={} ({:.2}/pkt) rate={:.0} Hz gap ms p50={:.1} p95={:.1} p99={:.1} max={:.1} >64ms={} >100ms={}",
            secs,
            self.packets,
            self.aus,
            self.aus as f64 / self.packets.max(1) as f64,
            self.samples as f64 / secs,
            pct(0.5),
            pct(0.95),
            pct(0.99),
            g.last().copied().unwrap_or(0.0),
            over(64.0),
            over(100.0),
        ));
        self.window_start = Some(now);
        self.packets = 0;
        self.aus = 0;
        self.samples = 0;
    }
}

/// How long to wait for the AirPods' first (handshake) reply before proceeding to
/// SET_FEATURES / REQUEST_NOTIFS. Mirrors AapSession's `HandshakeTimeout` (10 s).
const HANDSHAKE_TIMEOUT_MS: u32 = 10_000;

/// The AAP session: keep the link up, decode the mic, track battery/ANC/ear
/// detection, and broadcast state + overlay events. (Ported from the tray.)
fn run_receiver(ctx: Ctx) {
    let mac = ctx.mac;
    log("run_receiver: entered");
    let mut buf = [0u8; 8192];
    let mut decoder: Option<eld::Decoder> = None;
    // Whether we've announced "mic fully operational" for the current capture session
    // (fires when the buds actually start streaming audio, not just when it's requested).
    let mut mic_announced = false;
    // Uplink timing, logged every 30 s while the mic is on: the virtual mic's ring
    // only holds ~100 ms, so arrival gaps longer than that come out as silence.
    let mut mic_stats = MicStats::default();
    // RTBuddy heart-rate decoder (inert unless `hr_on`). Carry is reset per
    // connection so a partial frame never straddles a reconnect.
    let mut hr_decoder = hr::RtBuddyHeartRateDecoder::new();
    media::init(); // COM (MTA) for the SMTC ear-detection auto-pause
    volume::init(); // COM for the CA volume duck (same MTA)
    log("run_receiver: media init done");
    let mut last_anc = 0u8;
    // Hosts the AirPods report themselves connected to (AAP 0x2E), and our own
    // radio address so we can tell ourselves apart from the phone.
    let mut last_devices: Vec<(u64, [u8; 2])> = Vec::new();
    let mut local_radios = bt::local_radio_addresses();
    log(&format!(
        "bt: local radio(s): {}",
        local_radios.iter().map(|a| format!("{a:012x}")).collect::<Vec<_>>().join(", ")
    ));
    let mut last_saved_case = None;
    let mut last_case_refresh = None::<Instant>;
    let mut pending_card = false;
    // Consecutive failures to reach the AirPods. After a few (they're on the
    // iPhone / gone), we give up so we DON'T keep stealing them back — reset the
    // gate and wait for a fresh prompt/Connect.
    let mut reach_fails = 0u32;
    // Throttles the "have the AirPods come home?" check in the idle gate below.
    let mut resume_poll = Instant::now() - Duration::from_secs(60);
    // The user asked to connect — keep trying for a generous window (the AirPods
    // may take a few seconds to become reachable) before giving up. We never
    // *steal* here: a failed connect() doesn't pull them, and once connected a
    // drop releases the gate (below).
    // Consecutive `Driver::open()` failures. Distinct from `reach_fails`: this
    // one is about the *devnode*, not the AirPods.
    let mut open_fails = 0u32;
    let give_up = |ctx: &Ctx, fails: &mut u32| {
        *fails += 1;
        // A silent attempt must not block a later playback request for the
        // whole normal retry window. Only drop the pending intent, never the link.
        let mut pending = ctx.auto_attempt.lock().unwrap();
        let now = Instant::now();
        if pending.is_some_and(|a| a.expired(now) || a.saw_link) && !bt::is_connected(mac) {
            let attempt = pending.take().unwrap();
            let passive = attempt.passive;
            *fails = 0;
            let exit = passive && ctx.preconnect.lock().unwrap().failed(now);
            let nearby = ble_awake_recently(*ctx.ble_awake.lock().unwrap(), now, Duration::from_secs(15));
            if ctx.connect_requested.load(Ordering::Relaxed)
                && !ctx.user_disconnected.load(Ordering::Acquire)
                && ctx.playback_auto_switch.load(Ordering::Relaxed)
                && ctx.state.lock().unwrap().experimental_routing
            {
                if let Some(next) = attempt.retry(now, nearby, volume::any_render_audible(), exit) {
                    if passive {
                        ctx.preconnect.lock().unwrap().consume_retry();
                    }
                    *pending = Some(next);
                    log(&format!("routing: one automatic retry before handshake (short_link={} case_exit={exit})", attempt.saw_link));
                    audio_request(ctx.mac, true, "initial-link-retry");
                    return;
                }
            }
            ctx.connect_requested.store(false, Ordering::Relaxed);
            log(if passive {
                "routing: preconnect timed out, playback fallback armed"
            } else {
                "routing: playback connection timed out, case exit detection available"
            });
        } else if (pending.is_none() && *fails >= 25)
            || pending.is_some_and(|a| now.saturating_duration_since(a.started) >= Duration::from_secs(15))
        {
            pending.take();
            *fails = 0;
            ctx.connect_requested.store(false, Ordering::Relaxed);
            log("run_receiver: gave up reaching AirPods — releasing");
        }
    };
    loop {
        // Gate: stay idle until the user accepts the "connect?" prompt — OR until
        // Windows has the AirPods connected again on its own.
        //
        // That second clause is what was missing, and it is the whole reason a
        // phone call killed the PC audio for good. On a real call the buds stay
        // with the phone for minutes: we exhaust the ~18 s of connect retries,
        // `give_up` clears connect_requested, and then nothing ever tries again.
        // The BLE watcher cannot help — it re-arms only after the buds have been
        // ABSENT for 45 s and reappear, and during the call they are present and
        // advertising the whole time. Measured 2026-08-31: released at 14:37:05,
        // gave up at 14:38:17, and the session only came back at 14:38:33 because
        // the user pressed Connect by hand.
        //
        // Resuming on `is_connected` steals nothing: the OS link is already up, so
        // the buds have come home by themselves and we are only reopening our own
        // AAP channel. An explicit Disconnect still wins — that is a decision, not
        // a loss, so `user_disconnected` holds us off until Connect/Repair.
        if !ctx.connect_requested.load(Ordering::Relaxed) {
            if !ctx.user_disconnected.load(Ordering::Relaxed)
                && resume_poll.elapsed() >= Duration::from_secs(1)
            {
                resume_poll = Instant::now();
                if bt::is_connected(mac) {
                    log("run_receiver: Windows has the AirPods again — resuming the session");
                    ctx.connect_requested.store(true, Ordering::Relaxed);
                    continue;
                }
            }
            thread::sleep(PLAYBACK_POLL);
            continue;
        }
        let driver = match driver::Driver::open() {
            Ok(d) => {
                if reach_fails == 0 || reach_fails % 15 == 0 {
                    log("run_receiver: driver opened");
                }
                open_fails = 0;
                d
            }
            Err(_) => {
                log("run_receiver: driver open FAILED");
                ctx.state.lock().unwrap().connected = false;
                *ctx.driver_cell.lock().unwrap() = None;
                ctx.push_state();
                // Tell the two failures apart. If Windows has NO classic link to
                // the AirPods, the devnode is simply not published and failing to
                // open it is correct — wait. But if the OS *does* have them and we
                // still cannot open the driver, the devnode is wedged (Code 38:
                // the previous instance never unloaded), and no amount of retrying
                // clears that — the daemon.log shows 1587 such failures in a row.
                // Ask the elevated task to restart it; it re-checks the devnode and
                // no-ops if it turns out healthy. Rate-limited to once every 2 min.
                open_fails += 1;
                if open_fails >= 4 && bt::is_connected(mac) && devnode::request_recovery() {
                    log("run_receiver: driver wedged while the OS still has the AirPods — requested an elevated devnode restart");
                    ctx.overlay("Recovering the AirPods driver…");
                }
                give_up(&ctx, &mut reach_fails);
                thread::sleep(Duration::from_millis(1500));
                continue;
            }
        };
        *ctx.driver_cell.lock().unwrap() = Some(driver.clone());
        let connected = driver.connect(mac, aap::PSM_AACP).unwrap_or(false);
        if connected || reach_fails == 0 || reach_fails % 15 == 0 {
            log(&format!("run_receiver: connect({mac:#x}) = {connected}"));
        }
        if !connected {
            ctx.state.lock().unwrap().connected = false;
            ctx.push_state();
            give_up(&ctx, &mut reach_fails);
            // Poll fast (80 ms) while an automatic page is in flight so AAP opens
            // right as ACL completes instead of wasting up to 250 ms.
            let auto_in_flight = ctx.auto_attempt.lock().unwrap().is_some();
            let delay_ms = if auto_in_flight {
                80
            } else if reach_fails < 16 {
                250
            } else {
                1500
            };
            thread::sleep(Duration::from_millis(delay_ms));
            continue;
        }
        reach_fails = 0; // reached them — reset the give-up counter
        // Handshake order, mirroring refs/wpods AapSession.InitializeAsync:
        //   1. write HANDSHAKE
        //   2. wait for *any* inbound packet (up to HANDSHAKE_TIMEOUT_MS) — the
        //      buds answer the handshake before they will accept the feature /
        //      notification writes
        //   3. 100 ms settle, then SET_FEATURES + REQUEST_NOTIFS back-to-back.
        // The old code wrote all three with fixed 300 ms sleeps and `let _ =`,
        // which hid send failures and pushed the follow-ups before the buds had
        // answered. Send results are now logged (bytes written / Err).
        match driver.send(&aap::HANDSHAKE) {
            Ok(n) => log(&format!("run_receiver: HANDSHAKE sent — {n} bytes")),
            Err(e) => log(&format!("run_receiver: HANDSHAKE send FAILED — {e}")),
        }
        match driver.recv(HANDSHAKE_TIMEOUT_MS, &mut buf) {
            Ok(0) => log(&format!(
                "run_receiver: no handshake reply within {HANDSHAKE_TIMEOUT_MS}ms (no inbound bytes at all)"
            )),
            Ok(n) => {
                let hex: String = buf[..n.min(16)]
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<Vec<_>>()
                    .join(" ");
                log(&format!("run_receiver: handshake reply {n} bytes first16={hex}"));
            }
            Err(e) => log(&format!("run_receiver: handshake recv error — {e}")),
        }
        thread::sleep(Duration::from_millis(100));
        match driver.send(&aap::SET_FEATURES) {
            Ok(n) => log(&format!("run_receiver: SET_FEATURES sent — {n} bytes")),
            Err(e) => log(&format!("run_receiver: SET_FEATURES send FAILED — {e}")),
        }
        match driver.send(&aap::REQUEST_NOTIFS) {
            Ok(n) => log(&format!("run_receiver: REQUEST_NOTIFS sent — {n} bytes")),
            Err(e) => log(&format!("run_receiver: REQUEST_NOTIFS send FAILED — {e}")),
        }
        local_radios = bt::local_radio_addresses();
        last_devices.clear();
        let preconnected = ctx.auto_attempt.lock().unwrap().take()
            .filter(|a| a.passive).map(|a| a.started);
        ctx.preconnect.lock().unwrap().clear_unavailable();
        if let Some(router) = ctx.routing.lock().unwrap().as_mut() {
            router.open(&driver, preconnected.is_some());
        }
        if let Some(started) = preconnected {
            log(&format!("routing: preconnect handshake in {} ms", started.elapsed().as_millis()));
        }
        // Apply persisted Allow-"Off" mode preference (default true) on connect so
        // the AirPods Pro always allow switching to "Off" without manual re-toggling.
        if ctx.state.lock().unwrap().allow_off {
            match driver.send(&aap::feature_command(ipc::feature::ALLOW_OFF, true)) {
                Ok(n) => log(&format!("run_receiver: ALLOW_OFF enabled — {n} bytes")),
                Err(e) => log(&format!("run_receiver: ALLOW_OFF send FAILED — {e}")),
            }
        }
        {
            let mut st = ctx.state.lock().unwrap();
            ctx.wear.store(output_route::UNKNOWN, Ordering::Release);
            st.connected = true;
            st.multipoint.clear();
            st.link_stale = false; // fresh session — whatever was wedged is gone
        }
        pending_card = true;
        ctx.sync_peer_audio_hold();
        ctx.push_state();
        log("run_receiver: handshake done, connected=true");
        // We are back after losing the buds to another device. The AAP session
        // being up says nothing about the audio: Windows never tore the stream
        // down, so it will never rebuild it. Do what the user would do by hand.
        if ctx.audio_rebuild_pending.swap(false, Ordering::Relaxed) {
            // Only rebuild when THIS host actually holds audio worth restoring.
            // At tier 3 (nothing playing, no mic) a forced rebuild would only grab
            // the audio focus back — stealing it from the phone exactly when we
            // should be letting the phone take over. Consume the flag either way so
            // it cannot linger and fire later.
            if preconnected.is_none() && !ctx.routing_peer() && host_tier(&ctx).defends_audio() {
                let mac2 = mac;
                let pending = ctx.clone();
                thread::spawn(move || {
                    // Let the reconnect settle before touching the services, or the
                    // disable lands mid-setup and the rebuild has to happen twice.
                    thread::sleep(Duration::from_millis(1_500));
                    if pending.routing_peer() || !pending.connect_requested.load(Ordering::Relaxed) {
                        return;
                    }
                    log("audio: rebuilding the route after regaining the AirPods");
                    force_audio_rebuild(mac2);
                });
            } else {
                log("audio: skipping forced rebuild — host is silent (tier 3), consumed pending flag");
            }
        }
        // EXPERIMENT (opt-in): one-shot GATT discovery — walk the buds' GATT server as
        // a CLIENT to find any heart-rate characteristic we never enumerated. It wakes
        // hearing-assist and blocks the AAP loop while it listens, so it must NOT run in
        // normal use — it's gated behind the SORAPODS_GATT_PROBE env flag (start the
        // daemon with that var set to enable it). Runs once per session.
        if std::env::var_os("SORAPODS_GATT_PROBE").is_some() {
            static GATT_PROBED: AtomicBool = AtomicBool::new(false);
            if !GATT_PROBED.swap(true, Ordering::Relaxed) {
                for line in gatt::probe(&driver) {
                    log(&line);
                }
            }
        }
        hr_decoder.reset(); // fresh connection — drop any stale HR carry
        // Re-arm the HR stream if the user had it on before the (re)connect —
        // through the same retry path (the stream rarely starts first try).
        if ctx.hr_on.load(Ordering::Relaxed) {
            spawn_hr_retry(&ctx);
        }
        // Re-arm the hi-res mic uplink if it was engaged before the drop. The AirPods
        // forget their stream state on a BT disconnect, so without re-sending
        // START_AUDIO they never resume pushing 0x58 uplink packets — the device
        // looks connected but the virtual mic stays silent (and the app, seeing no
        // input, churns the audio device connecting/disconnecting). Drop the decoder
        // so the first packet after the resume lays a fresh silence cushion.
        decoder = None;
        mic_announced = false; // re-announce "operational" once audio resumes
        if ctx.mic_on.load(Ordering::Relaxed) {
            let _ = driver.send(&aap::START_AUDIO);
            log("run_receiver: re-armed hi-res mic uplink (mic was on before reconnect)");
        }

        let mut we_paused = false;
        let mut prev_ear = [false; 2]; // last [primary, secondary] in-ear state
        let mut last_status = Instant::now();
        let mut heartbeat = Instant::now();
        // ---- AAP keepalive: a probe with an expected answer, TCP-ACK style ----
        //
        // This is the detection that was missing. On 2026-08-31 the sound died for
        // ten and a half minutes while `driver.status()` read Ok(2) every second,
        // the Bluetooth device stayed connected and the endpoint stayed OK: there
        // was no passive signal to watch, anywhere. But an AAP control command is
        // acknowledged — the buds echo a status packet — so we can ASK instead of
        // waiting. Silence in response to a question is itself the signal.
        //
        // The probe re-asserts the noise mode the buds are already in: a write they
        // answer, that changes nothing audible. It runs only while this host is
        // actually playing something (a dead link matters then, and only then), and
        // two unanswered probes in a row trigger the same rebuild the user performs
        // by hand.
        let mut keepalive = Instant::now();
        // (when the probe was sent, what `last_data` was at that moment)
        let mut probe_pending: Option<(Instant, Instant)> = None;
        let mut probe_misses = 0u32;
        let mut _last_audio = Instant::now(); // last time hi-res mic SDUs arrived
        let mut status_fails = 0u32;
        let mut low_warned = false; // low-battery overlay fired (hysteresis)
        let mut case_low_warned = false; // case low-battery overlay fired
        let mut case_zero = case_battery::ZeroGuard::default();
        let mut accept_case = |b: &aap::Battery, at: u64| {
            if let Some(level) = b.case {
                if !last_saved_case.is_some_and(|(pct, t)| pct == level && at.saturating_sub(t) < 60) {
                    save_case_battery(mac, level, at);
                    last_saved_case = Some((level, at));
                    log(&format!("battery: direct case={level}% charging={}", b.case_charging));
                }
                if level <= 15 && !case_low_warned {
                    ctx.overlay(&format!("Case battery low — {level}%"));
                    case_low_warned = true;
                } else if level > 20 {
                    case_low_warned = false;
                }
            }
        };
        // Per-bud ear status, to notify on the transition into the case.
        let mut wear = wear_route::WearRoute::default();
        let mut prev_status = [aap::EarStatus::Disconnected; 2];
        // HR diagnostics (logged every ~3s while monitoring).
        let mut hr_last_log = Instant::now();
        let (mut hr_bytes, mut hr_frames, mut hr_samples) = (0usize, 0u32, 0u32);
        // Frames carrying the type-19 heart-rate signature `08 13 1a 12` (vs the
        // 50 Hz type-16 raw-PPG flood, which shares the RTBuddy prefix).
        let mut hr_type19 = 0u32;
        let mut hr_type14 = 0u32; // activity-classifier (svc 14) frames
        // Diagnose stale-"connected": throttled log of the raw driver status when
        // it isn't a clean 2, so we can see what "cased" vs "both-out-resting"
        // actually report (the teardown decision hinges on them differing).
        let mut status_diag = Instant::now();
        // Zombie-channel detection. The channel can sit OPEN but silent for as long
        // as Windows still sees the AirPods (observed: 56 minutes) — `status_fails`
        // is reset every pass in that case, so the loop never releases and never
        // rebuilds, and the in-place mic re-arm below is gated behind `mic_on`. With
        // the mic off nothing ever nudges it: the AirPods are attached to the PC but
        // not to us, and the hi-res mic is dead. We surface that as `link_stale` so
        // the app can offer "Repair connection" (its button used to be hidden,
        // because `connected` stays true), and we nudge in place first.
        let mut link_stale = false;
        let mut last_link_nudge = Instant::now();
        // Last time an AAP packet actually arrived. The driver State drops to 0
        // both on a transient channel re-negotiation (e.g. both buds just left the
        // ears) and on a real disconnect (cased / on the phone) — status alone
        // can't tell them apart, so data flow is the tie-breaker.
        let mut last_data = Instant::now();
        // Rate-limit the in-place mic-uplink re-arm (see the stall handler below).
        let mut last_mic_rearm = Instant::now();
        loop {
            // The user pressed Disconnect (connect_requested cleared) — release.
            if !ctx.connect_requested.load(Ordering::Relaxed) {
                log("run_receiver: disconnect requested — releasing");
                ctx.state.lock().unwrap().connected = false;
                *ctx.driver_cell.lock().unwrap() = None;
                ctx.push_state();
                break;
            }
            // The user pressed "Repair connection": drop + reopen the driver for a
            // fresh AAP session + ATT channel. connect_requested stays set, so the
            // outer loop reconnects instead of releasing.
            if ctx.wants_reconnect.swap(false, Ordering::Relaxed) {
                log("run_receiver: repair requested — reopening AACP channel");
                *ctx.driver_cell.lock().unwrap() = None;
                break;
            }
            if let Ok(n) = driver.recv(2000, &mut buf) {
                if n > 0 {
                    last_data = Instant::now();
                    if link_stale {
                        link_stale = false;
                        ctx.state.lock().unwrap().link_stale = false;
                        ctx.push_state();
                        log("run_receiver: AAP channel talking again — link_stale cleared");
                    }
                    let data = &buf[..n];
                    // Forward the raw packet to the full app (if attached) so it
                    // runs its own AAP session over us.
                    ctx.forward_l2cap(data);
                    // Heart rate (opt-in): feed each chunk into the RTBuddy
                    // decoder; publish the latest validated BPM. Inert when off.
                    if ctx.hr_on.load(Ordering::Relaxed) {
                        hr_bytes += data.len();
                        if hr::contains_frame_prefix(data) {
                            hr_frames += 1;
                            ctx.hr_stream_live.store(true, Ordering::Relaxed);
                            // Count activity-classifier (type 14: `08 0e 1a`) frames
                            // too — diagnostic only; they don't block heart rate.
                            if data.windows(3).any(|w| w == [0x08, 0x0e, 0x1a]) {
                                hr_type14 += 1;
                            }
                            // Only the 1 Hz heart-rate stream carries `08 13 1a 12`
                            // (type 19, 18-byte payload). Dump those; the 50 Hz
                            // type-16 raw-PPG frames share the prefix and would
                            // drown the log, so we only count them (hr_frames).
                            if data.windows(4).any(|w| w == [0x08, 0x13, 0x1a, 0x12]) {
                                hr_type19 += 1;
                                let dump: String = data
                                    .iter()
                                    .take(48)
                                    .map(|b| format!("{b:02x}"))
                                    .collect::<Vec<_>>()
                                    .join(" ");
                                log(&format!("HR type-19 ({} bytes): {dump}", data.len()));
                            }
                        }
                        let samples = hr_decoder.feed(data);
                        hr_samples += samples.len() as u32;
                        if !samples.is_empty() {
                            // Rendezvous with the retry thread: the stream is live.
                            ctx.hr_got_sample.store(true, Ordering::Relaxed);
                        }
                        for sample in &samples {
                            ctx.hr_db.sample(ctx.mac, *sample);
                        }
                        if let Some(bpm) = samples.into_iter().last().map(|s| s.bpm) {
                            let changed = {
                                let mut s = ctx.state.lock().unwrap();
                                let c = s.heart_rate != Some(bpm);
                                s.heart_rate = Some(bpm);
                                c
                            };
                            if changed {
                                ctx.push_state();
                            }
                        }
                        if hr_last_log.elapsed() >= Duration::from_secs(3) {
                            log(&format!(
                                "HR diag: bytes={hr_bytes} prefix={hr_frames} type14={hr_type14} type19={hr_type19} bpm_samples={hr_samples}"
                            ));
                            hr_last_log = Instant::now();
                            hr_bytes = 0;
                            hr_frames = 0;
                            hr_type19 = 0;
                            hr_type14 = 0;
                            hr_samples = 0;
                        }
                    } else if ctx.state.lock().unwrap().heart_rate.take().is_some() {
                        ctx.push_state();
                    }
                    // Hi-res mic: decode the 0x58 uplink AUs → feed the virtual mic.
                    if ctx.mic_on.load(Ordering::Relaxed) {
                        if aap::is_audio_packet(data) {
                            _last_audio = Instant::now(); // watchdog: stream alive
                            if decoder.is_none() {
                                decoder = eld::Decoder::new();
                                // Prime the ring with silence so the first real
                                // AUs don't land in an empty buffer. The driver
                                // trims this back to its steady-state target on
                                // the same write (MicPipe.cpp), and trimmed
                                // silence costs nothing — so err on the generous
                                // side here rather than risk an opening underrun.
                                ctx.pipe.write(&[0i16; 3840]);
                            }
                            if let Some(dec) = decoder.as_mut() {
                                let mut out: Vec<i16> = Vec::new();
                                let mut aus = 0u32;
                                aap::for_each_au(data, |au| {
                                    aus += 1;
                                    out.extend_from_slice(dec.decode(au))
                                });
                                mic_stats.packet(aus, out.len());
                                if !out.is_empty() {
                                    ctx.pipe.write(&out);
                                    // First real PCM reached the virtual mic — the hi-res
                                    // uplink is fully operational end-to-end. Announce once.
                                    if !mic_announced {
                                        mic_announced = true;
                                        ctx.overlay("Microphone ready — high quality");
                                    }
                                }
                            }
                        }
                    } else if decoder.is_some() {
                        decoder = None;
                        mic_announced = false; // mic released — next session re-announces
                        mic_stats = MicStats::default();
                    }
                    if matches!(data.get(4), Some(0x0e | 0x2e)) {
                        if data[4] == 0x2e && local_radios.is_empty() {
                            local_radios = bt::local_radio_addresses();
                        }
                        let mut wake_a2dp_why: Option<&'static str> = None;
                        {
                            let mut routing = ctx.routing.lock().unwrap();
                            if let Some(router) = routing.as_mut() {
                                let now = Instant::now();
                                let prev_remote = router.session.remote();
                                let prev_local_handoff = router.session.local_handoff();
                                let prev_local_plays_only = router.session.local_plays_only();
                                let list = if data[4] == 0x0e {
                                    router.session.source(data, now);
                                    router.session.priority(now, true)
                                } else {
                                    router.session.hosts(data, &local_radios, now)
                                };
                                if let Some(packet) = list {
                                    smart_routing::send(&driver, &packet, "priority list");
                                }
                                if data[4] == 0x2e
                                    && router.session.should_wake_a2dp_on_hosts(
                                        prev_local_handoff,
                                        prev_local_plays_only,
                                        now,
                                    )
                                {
                                    wake_a2dp_why = Some("hosts-wake");
                                } else if data[4] == 0x0e
                                    && router.session.should_wake_a2dp_on_idle(prev_remote, now)
                                {
                                    wake_a2dp_why = Some("idle-after-claim");
                                }
                                if router.session.remote() {
                                    we_paused = false;
                                }
                            }
                        }
                        ctx.sync_peer_audio_hold();
                        if let Some(why) = wake_a2dp_why {
                            restart_a2dp_via_bridge(&ctx, why, false);
                        }
                    }
                    // Multipoint: the AirPods' own list of connected hosts. This is
                    // the earliest warning we get — in the 2026-08-31 capture the
                    // phone appeared here 3.2 s before Windows dropped us, and it is
                    // the ONLY signal that moves when the buds hand the audio over
                    // while every Windows-side indicator stays healthy.
                    if let Some(devs) = aap::parse_connected_devices(data) {
                        if devs != last_devices {
                            let all_described: Vec<ipc::ConnectedDevice> = devs
                                .iter()
                                .map(|(a, flags)| describe_device(*a, *flags, &local_radios))
                                .collect();
                            let visible_devs = visible_multipoint_hosts(&devs, &local_radios);
                            let list: Vec<ipc::ConnectedDevice> = visible_devs
                                .iter()
                                .map(|(a, flags)| describe_device(*a, *flags, &local_radios))
                                .collect();
                            log(&format!(
                                "multipoint: {} device(s) on the AirPods ({} active): {}",
                                all_described.len(),
                                list.len(),
                                all_described.iter()
                                    .zip(devs.iter())
                                    .map(|(d, (_, f))| {
                                        format!(
                                            "{} [{}] {} flags={}",
                                            d.address,
                                            d.kind,
                                            d.name,
                                            aap::flags_hex(*f)
                                        )
                                    })
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            ));
                            ctx.state.lock().unwrap().multipoint = list;
                            ctx.push_state();
                            last_devices = devs;
                        }
                    }
                    // Audio-route diagnostics — see aap::route_diag. Rare packets,
                    // so logging them unconditionally costs nothing.
                    if let Some((op, dump)) = aap::route_diag(data) {
                        log(&format!(
                            "route: 0x{op:02X} {} ({} bytes): {dump}",
                            aap::route_opcode_name(op),
                            data.len()
                        ));
                    }
                    if let Some(mut b) = aap::parse_battery(data) {
                        ctx.set_wear(wear.charging(b.left.map(|_| b.left_charging), b.right.map(|_| b.right_charging)));
                        case_zero.filter(&mut b, Instant::now());
                        ctx.cache_replay(0, data); // replay to a newly-attached app
                        let at = case_battery::now();
                        let (batt_text, changed_batt) = {
                            let mut s = ctx.state.lock().unwrap();
                            let old = (s.battery.left, s.battery.right, s.battery.case);
                            if b.left.is_some() {
                                s.battery.left = b.left;
                                s.battery.left_charging = b.left_charging;
                            }
                            if b.right.is_some() {
                                s.battery.right = b.right;
                                s.battery.right_charging = b.right_charging;
                            }
                            ctx.case_meter.lock().unwrap().direct(&mut s.battery, &b, at);
                            if b.headphone.is_some() {
                                s.battery.headphone = b.headphone;
                                s.battery.headphone_charging = b.headphone_charging;
                            }
                            let new = (s.battery.left, s.battery.right, s.battery.case);
                            (battery_text(&s.battery, s.connected), old != new)
                        };
                        accept_case(&b, at);
                        if changed_batt {
                            // Brief 0x04 battery diagnostic (only when a level moved).
                            let s = ctx.state.lock().unwrap();
                            log(&format!(
                                "battery: 0x04 left={} right={} case={} (charging L={} R={} C={})",
                                fmt_pct(s.battery.left),
                                fmt_pct(s.battery.right),
                                fmt_pct(b.case),
                                s.battery.left_charging,
                                s.battery.right_charging,
                                b.case_charging,
                            ));
                        }
                        ctx.push_state();
                        if pending_card {
                            ctx.overlay(&format!("Connected  ·  {batt_text}"));
                            pending_card = false;
                        }
                        // Low-battery notification: warn once when either bud
                        // falls to <=20%, re-arm only after it recovers above 25%
                        // (hysteresis so it doesn't spam around the threshold).
                        let low = {
                            let s = ctx.state.lock().unwrap();
                            [s.battery.left, s.battery.right].into_iter().flatten().min()
                        };
                        if let Some(min) = low {
                            if min <= 20 && !low_warned {
                                ctx.overlay(&format!("Battery low — {min}%"));
                                low_warned = true;
                            } else if min > 25 {
                                low_warned = false;
                            }
                        }
                    }
                    if let Some(m) = aap::parse_anc_mode(data) {
                        ctx.cache_replay(1, data); // replay to a newly-attached app
                        // Ignore transitional echoes that don't match a recent user
                        // command (the buds briefly report Off when switching modes
                        // quickly). Accept once it matches, or when nothing is
                        // pending / the window passed (an external change).
                        let accept = match *ctx.anc_cmd.lock().unwrap() {
                            Some((target, t)) if t.elapsed() < Duration::from_millis(1500) => {
                                m == target
                            }
                            _ => true,
                        };
                        if accept {
                            ctx.state.lock().unwrap().anc = m;
                            ctx.push_state();
                            if last_anc != 0 && m != last_anc {
                                ctx.overlay(aap::anc_name(m));
                            }
                            last_anc = m;
                        }
                    }
                    // Sync the feature toggles from the AirPods' own status echoes
                    // (0x01 = on, 0x02 = off), so the tray checkmarks reflect the
                    // real device state — including whatever the iPhone last set.
                    {
                        let mut changed = false;
                        let mut s = ctx.state.lock().unwrap();
                        for (id, field) in [
                            (ipc::feature::CONVERSATIONAL_AWARENESS, 0),
                            (ipc::feature::ADAPTIVE_VOLUME, 1),
                            (ipc::feature::ALLOW_OFF, 2),
                        ] {
                            if let Some(v) = aap::parse_control_value(data, id) {
                                let on = v == 0x01;
                                let slot = match field {
                                    0 => &mut s.conversational_awareness,
                                    1 => &mut s.adaptive_volume,
                                    _ => &mut s.allow_off,
                                };
                                if *slot != on {
                                    *slot = on;
                                    changed = true;
                                }
                            }
                        }
                        drop(s);
                        if changed {
                            ctx.push_state();
                        }
                    }
                    // Conversational Awareness: the AirPods signal speech start/stop;
                    // we (the host, single volume owner) duck/restore the volume.
                    if let Some(status) = aap::parse_conversational_awareness(data) {
                        // Don't duck while the hi-res mic is in use (you're on a
                        // call — you ARE talking, but the call audio shouldn't
                        // drop). Restore if a duck was already in progress.
                        if ctx.mic_on.load(Ordering::Relaxed) {
                            ctx.conv_duck.lock().unwrap().restore();
                        } else {
                            ctx.conv_duck.lock().unwrap().on_status(status);
                        }
                    }
                    if let Some((model, firmware, serial)) = aap::parse_metadata(data) {
                        // Device identity (0x1D): store model/firmware/serial once.
                        let changed = {
                            let mut s = ctx.state.lock().unwrap();
                            let c = s.model != model;
                            if c {
                                s.model = model.clone();
                                s.firmware = firmware;
                                s.serial = serial;
                            }
                            c
                        };
                        if changed {
                            log(&format!("device metadata: model={model}"));
                            ctx.push_state();
                        }
                    }
                    if let Some((primary, secondary)) = aap::parse_ear_detection(data) {
                        // "In case" notification on the transition into the case.
                        // Ear-detection reports both buds together (never partial,
                        // unlike the battery packet) and comes over AAP — so this
                        // is reliable with no BLE, hence no audio static.
                        let now = [primary, secondary];
                        if now != prev_status {
                            log(&format!("output: ears {now:?}"));
                        }
                        ctx.set_wear(wear.ears(now));
                        for i in 0..2 {
                            if now[i] == aap::EarStatus::InCase
                                && prev_status[i] != aap::EarStatus::InCase
                            {
                                ctx.overlay("AirPod in case");
                                // Request fresh notifications on a physical case event.
                                // Never restart audio or poll continuously for a closed case.
                                if last_case_refresh.is_none_or(|t| t.elapsed() >= Duration::from_secs(10)) {
                                    last_case_refresh = Some(Instant::now());
                                    if driver.send(&aap::REQUEST_NOTIFS).is_ok() {
                                        log("battery: requested notifications after earbud entered case");
                                    }
                                }
                                break; // one overlay even if both go in at once
                            }
                        }
                        prev_status = now;
                        // 0x04 is a transitional (in-motion) value — hold the prior
                        // in-ear state for that bud instead of reading it as "out",
                        // so a bud being handled doesn't trigger a false auto-pause.
                        let new_ear = [
                            if primary.is_transitional() { prev_ear[0] } else { primary.in_ear() },
                            if secondary.is_transitional() { prev_ear[1] } else { secondary.in_ear() },
                        ];
                        if new_ear != prev_ear {
                            if ctx.ear_detection_enabled.load(Ordering::Relaxed)
                                && !ctx.routing.lock().unwrap().as_ref().is_some_and(|r| r.session.remote()) {
                                let all_in = new_ear[0] && new_ear[1];
                                let was_wearing = prev_ear[0] || prev_ear[1];
                                if all_in {
                                    // both back in the ears → resume what we paused
                                    if we_paused {
                                        media::play();
                                        we_paused = false;
                                    }
                                } else if was_wearing && media::is_playing() {
                                    // a bud was just removed (Apple-style: pause on a
                                    // single removal, not only when both are out)
                                    media::pause();
                                    we_paused = true;
                                }
                            } else {
                                we_paused = false;
                            }
                            prev_ear = new_ear;
                        }
                    }
                }
            }
            // No idle nap needed: `driver.recv(2000, ..)` already blocks up to 2 s
            // on the pipe, waking the instant a packet arrives (zero busy-polling).
            // Hi-res mic stall handling. Linux PR #655 re-armed the uplink (STOP→START)
            // on a stall, but on a weak RF link that churn tips the L2CAP link into a
            // full reconnect and drops the call — so we never touch the uplink here.
            // Crucially, while the mic is IN USE we leave the stream completely alone:
            // a silence is just you not speaking (muted / listening), not a fault, and
            // dropping the decoder mid-call would glitch the next words. We only reset
            // the clock and drop the decoder when the mic is NOT in use, so the next
            // capture session starts from a clean silence cushion.
            if ctx.mic_on.load(Ordering::Relaxed) {
                // in use — do nothing
            } else {
                _last_audio = Instant::now();
                if decoder.is_some() {
                    decoder = None;
                    mic_announced = false;
                }
            }
            if let Some(zero) = case_zero.ready(Instant::now()) {
                let at = case_battery::now();
                {
                    let mut s = ctx.state.lock().unwrap();
                    ctx.case_meter.lock().unwrap().direct(&mut s.battery, &zero, at);
                }
                accept_case(&zero, at);
                ctx.push_state();
            }
            // Did the outstanding probe get its ACK? Any inbound AAP packet counts:
            // we are asking whether the channel carries traffic at all, not which
            // reply came back.
            let sharing = ctx.routing_peer();
            if sharing {
                // A quiet shared AAP channel is not evidence of a broken audio route.
                probe_pending = None;
                probe_misses = 0;
            }
            if let Some((sent_at, baseline)) = probe_pending {
                if last_data > baseline {
                    probe_pending = None;
                    if probe_misses > 0 {
                        log("keepalive: answered — channel alive again");
                        probe_misses = 0;
                    }
                } else if sent_at.elapsed() >= Duration::from_secs(5) {
                    probe_pending = None;
                    probe_misses += 1;
                    log(&format!("keepalive: NO answer in 5s (miss {probe_misses}/2)"));
                    if probe_misses >= 2 && (ctx.mic_on.load(Ordering::Relaxed) || volume::any_render_audible()) {
                        probe_misses = 0;
                        // Two unanswered probes while audio should be playing: the
                        // buds are not listening to us, however healthy Windows
                        // claims everything is. Do what the user does by hand.
                        log("keepalive: link is dead despite a healthy status — rebuilding the audio route");
                        ctx.overlay("Restoring audio");
                        let mac2 = mac;
                        thread::spawn(move || force_audio_rebuild(mac2));
                    }
                }
            }
            // Send the next probe, but only while this host is actually playing.
            if !sharing && probe_pending.is_none() && keepalive.elapsed() >= Duration::from_secs(30) {
                keepalive = Instant::now();
                let mode = ctx.state.lock().unwrap().anc;
                if mode != 0
                    && (ctx.mic_on.load(Ordering::Relaxed) || volume::any_render_audible())
                {
                    let baseline = last_data;
                    if driver.send(&aap::anc_command(mode)).is_ok() {
                        probe_pending = Some((Instant::now(), baseline));
                    }
                }
            }
            // Heartbeat, logged UNCONDITIONALLY every 60 s.
            //
            // On 2026-08-31 the audio died for ten and a half minutes and the log
            // held not one line: `driver.status()` read Ok(2) every second, so the
            // whole diagnostic path below — the status diag, the link_stale check,
            // the release decision — sat inside the `else` branch and never ran.
            // We were blind by construction. This says, once a minute, how long it
            // has actually been since an AAP packet arrived, so the next time the
            // sound stops we can tell a quiet channel from a healthy one.
            if heartbeat.elapsed() >= Duration::from_secs(60) {
                heartbeat = Instant::now();
                log(&format!(
                    "heartbeat: aap_data_age={}ms status={:?} mic={} tier_probe_ok=true",
                    last_data.elapsed().as_millis(),
                    driver.status(),
                    ctx.mic_on.load(Ordering::Relaxed)
                ));
            }
            if last_status.elapsed() >= Duration::from_secs(1) {
                last_status = Instant::now();
                let st = driver.status();
                if !matches!(st, Ok(2)) && status_diag.elapsed() >= Duration::from_secs(2) {
                    let both_out = !prev_ear[0] && !prev_ear[1];
                    log(&format!(
                        "status diag: st={st:?} both_out={both_out} fails={status_fails} data_age={}ms",
                        last_data.elapsed().as_millis()
                    ));
                    status_diag = Instant::now();
                }
                if matches!(st, Ok(2)) {
                    status_fails = 0;
                } else {
                    // The driver State reads not-connected far more often than a real
                    // loss: whenever the buds play audio, the A2DP stream contends for the
                    // radio and the AAP channel goes quiet, and an idle channel reads the
                    // same. Tearing down on it churns a reconnect that toggles the OS
                    // audio link and kicks calls / playback. So don't trust the driver
                    // State — trust Windows' own BT status: hold the session as long as
                    // the OS still sees the AirPods connected, and give up only once it
                    // has lost them for a few seconds (really cased / handed to the phone).
                    //
                    // This used to call `bt::find_airpods().is_some()`, which does NOT
                    // answer that question: it enumerates with `fReturnRemembered` and
                    // never reads `fConnected`, so it is `Some` for any *paired* device,
                    // connected or not. The branch was therefore always taken and
                    // `status_fails` was pinned at 0 forever — the session was never
                    // released after the buds went to the phone, `connected` stayed true,
                    // the BLE watcher (which only scans while disconnected) never re-armed,
                    // and nothing ever asked for the audio back. That is the "loses the
                    // audio and never recovers" bug; daemon.log shows its signature as
                    // `fails=0` next to a data_age climbing past 42 s. `bt::is_connected`
                    // asks the real question.
                    let release = if bt::is_connected(mac) {
                        status_fails = 0; // still connected to Windows — keep the session
                        // Connected, but the AAP channel may have stalled (not just idle).
                        // If the hi-res mic is engaged and the channel has been silent for
                        // a while, the mic uplink has died — rebuild the channel IN PLACE
                        // (drop + reopen, which re-arms START_AUDIO on the handshake) to
                        // recover it, WITHOUT toggling the OS audio, so the mic comes back
                        // and the call isn't kicked. connect_requested stays set → the
                        // outer loop reopens the L2CAP channel, no set_audio_connected.
                        // Mic engaged but the AAP channel has gone silent — the uplink
                        // may have stalled. NEVER drop the channel here: the user is on a
                        // call, so a reconnect kicks it, and repeated drop+reopen churn
                        // bricks the driver into Code 38 (a self-feeding "driver open
                        // FAILED" loop). Instead re-arm the uplink IN PLACE by re-sending
                        // START_AUDIO on the still-open channel, at most once every few
                        // seconds. If it was just a silence (you not speaking), this is a
                        // harmless no-op; if the stream really stopped, it nudges the 0x58
                        // uplink back WITHOUT touching the L2CAP link.
                        if ctx.mic_on.load(Ordering::Relaxed)
                            && last_data.elapsed() >= Duration::from_secs(8)
                            && last_mic_rearm.elapsed() >= Duration::from_secs(5)
                        {
                            log("run_receiver: mic uplink silent — re-arming START_AUDIO in place");
                            let _ = driver.send(&aap::START_AUDIO);
                            last_mic_rearm = Instant::now();
                        }
                        // Zombie channel: open, the OS still sees the buds, but nothing
                        // has arrived for a long while and the mic isn't on (so the
                        // re-arm above never fires). Nudge IN PLACE first — re-assert
                        // the noise mode we already believe is active. That's a write
                        // the buds accept, it changes nothing audible, and if the link
                        // is alive at all they answer with a 0x0D control status, which
                        // clears the flag above. We deliberately do NOT drop + reopen
                        // the driver here: that is what "Repair connection" does, and
                        // repeated drop+reopen churn is what bricks it into Code 38.
                        // Recovery stays the user's call — we just make it offerable.
                        if !ctx.mic_on.load(Ordering::Relaxed)
                            && last_data.elapsed() >= Duration::from_secs(30)
                        {
                            if !link_stale {
                                link_stale = true;
                                ctx.state.lock().unwrap().link_stale = true;
                                ctx.push_state();
                                log("run_receiver: AAP channel silent >30s with mic off — link_stale set");
                            }
                            if last_link_nudge.elapsed() >= Duration::from_secs(30) {
                                let mode = ctx.state.lock().unwrap().anc;
                                if mode != 0 {
                                    log("run_receiver: nudging the silent channel in place (re-assert noise mode)");
                                    let _ = driver.send(&aap::anc_command(mode));
                                }
                                last_link_nudge = Instant::now();
                            }
                        }
                        false
                    } else {
                        status_fails += 1;
                        status_fails >= 3
                    };
                    if release {
                        // BLE scanning is suspended while connected. On a short
                        // listening session we may never see the closed case
                        // advert. Re-arm from the paired earbuds' report only
                        // when BOTH buds were confirmed in the case (Issue 03).
                        let returned_to_case = returned_to_case_on_disconnect(
                            prev_status,
                            ctx.wear.load(Ordering::Acquire),
                        );
                        if returned_to_case {
                            ctx.cancel_delayed_preconnect(false);
                            *ctx.preconnect.lock().unwrap() = preconnect::Preconnect::default();
                            *ctx.ble_awake.lock().unwrap() = Some((Instant::now(), false));
                        }
                        // Which tier did we hold when the link went? That decides
                        // whether the loss was legitimate under Apple's order (see
                        // `Tier`) or a tier-3 event on another device jumping the
                        // queue — an iPhone notification chime being the case here.
                        let tier = host_tier(&ctx);
                        let cooling = ctx
                            .last_reclaim
                            .lock()
                            .unwrap()
                            .is_some_and(|t| t.elapsed() < RECLAIM_COOLDOWN);
                        log(&format!(
                            "run_receiver: AirPods no longer connected (OS) — releasing (host tier {}{})",
                            tier.label(),
                            if cooling { ", reclaim cooling down" } else { "" }
                        ));
                        ctx.overlay("Disconnected");
                        ctx.hr_db.end_session();
                        {
                            let mut s = ctx.state.lock().unwrap();
                            s.connected = false;
                            s.heart_rate = None; // stale once the link is gone
                        }
                        *ctx.driver_cell.lock().unwrap() = None;
                        ctx.sync_peer_audio_hold();
                        hr_decoder.reset(); // drop HR carry across the reconnect
                        last_anc = 0;
                        last_case_refresh = None;
                        // Arm the rebuild regardless of tier. The tier decides
                        // whether it is worth CHASING the buds; it must not decide
                        // whether the audio gets repaired once they are back. Most
                        // of the user's losses happen at tier 3 (they picked up the
                        // phone with nothing playing here), and those were exactly
                        // the ones that never recovered.
                        let codec_restore = {
                            let mut switch = ctx.codec_switch.lock().unwrap();
                            if returned_to_case {
                                switch.restoring = false;
                            }
                            switch.restoring
                        };
                        let regular = !codec_restore && !returned_to_case && !ctx.routing_peer();
                        ctx.audio_rebuild_pending.store(regular, Ordering::Relaxed);
                        if codec_restore {
                            log("codec-switch: waiting for the scheduled audio reconnect");
                        } else if regular && tier.defends_audio() && !cooling {
                            // We were playing or on a call: a notification on the
                            // phone doesn't outrank that. Keep `connect_requested`
                            // set so the AAP session re-opens as soon as the audio
                            // link is back, and let the campaign clear it if the
                            // phone turns out to be holding them for real.
                            spawn_reclaim(&ctx, tier);
                        } else {
                            // Nothing of ours was playing — never reconnect on our
                            // own (that would steal them back from the iPhone).
                            // Wait for the BLE watcher / a prompt.
                            ctx.connect_requested.store(false, Ordering::Relaxed);
                        }
                        ctx.push_state();
                        break;
                    }
                }
            }
        }
        thread::sleep(PLAYBACK_POLL);
    }
}

/// Auto-activate: enable the hi-res stream when an app records from the virtual
/// mic, disable it (debounced) when it stops, and restore A2DP stereo.
fn poll_mic(ctx: Ctx) {
    const MIC_IDLE_STOP_POLLS: u32 = 20; // 20 × 500 ms = 10 s (bridges VAD/probe gaps)
    let mut prev = ctx.pipe.status();
    let mut idle = 0u32;
    let mut on = false;
    loop {
        thread::sleep(Duration::from_millis(500));
        // Self-healing: `status()` reopens the pipe if it wasn't ready at boot or the
        // handle broke, so mic auto-detection never dies silently.
        let cur = ctx.pipe.status();
        let capturing = cur != prev;
        prev = cur;
        if !ctx.auto_mode.load(Ordering::Relaxed) {
            on = ctx.mic_on.load(Ordering::Relaxed);
            continue;
        }
        if capturing {
            idle = 0;
            if !on {
                on = true;
                ctx.mic_on.store(true, Ordering::Relaxed);
                if let Some(drv) = ctx.driver_cell.lock().unwrap().clone() {
                    let _ = drv.send(&aap::START_AUDIO);
                }
                ctx.overlay("Using the AirPods microphone");
                ctx.push_state();
            }
        } else {
            idle += 1;
            if on && idle >= MIC_IDLE_STOP_POLLS {
                on = false;
                ctx.mic_on.store(false, Ordering::Relaxed);
                // No STOP_AUDIO, no A2DP restore and no overlay — see the note in
                // set_mic(). Clearing `mic_on` stops the decoding; the uplink stays
                // armed so we never cross the exit that leaves playback on one side.
                ctx.push_state();
            }
        }
    }
}

/// `%LOCALAPPDATA%\Sorapods\config.json`.
fn config_path() -> Option<std::path::PathBuf> {
    std::env::var("LOCALAPPDATA")
        .ok()
        .map(|la| std::path::Path::new(&la).join("Sorapods").join("config.json"))
}

/// Read `stereo_lock` from config.json (default `true` when absent/unreadable).
fn load_stereo_lock() -> bool {
    let Some(path) = config_path() else { return true };
    let Ok(text) = std::fs::read_to_string(&path) else { return true };
    serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|v| v.get("stereo_lock").and_then(|b| b.as_bool()))
        .unwrap_or(true)
}

/// Persist `stereo_lock` to config.json while preserving other keys (such as
/// `last_case_battery`). Best-effort; never blocks the daemon.
fn save_stereo_lock(enabled: bool) {
    update_config_json(|obj| {
        obj.insert("stereo_lock".into(), serde_json::json!(enabled));
    });
}

/// Only persist reports from the paired AAP channel, never charging flags.
fn load_case_battery(mac: u64) -> case_battery::Meter {
    let saved = config_path().and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .unwrap_or_default();
    if saved["last_case_device"].as_u64().is_some_and(|id| id != mac) {
        return case_battery::Meter::default();
    }
    let level = saved["last_case_battery"].as_u64().filter(|&n| n <= 100).map(|n| n as u8);
    let at = saved["last_case_updated_at"].as_u64().filter(|&t| t > 0 && t <= case_battery::now());
    case_battery::Meter::new(level, at)
}

fn save_case_battery(mac: u64, pct: u8, at: u64) {
    update_config_json(|obj| {
        obj.insert("last_case_battery".into(), pct.into());
        obj.insert("last_case_updated_at".into(), at.into());
        obj.insert("last_case_device".into(), mac.into());
        obj.remove("last_case_charging");
    });
}

/// Read `allow_off` ("允许关闭模式") from config.json (default `true`).
fn load_allow_off() -> bool {
    let Some(path) = config_path() else { return true };
    let Ok(text) = std::fs::read_to_string(&path) else { return true };
    serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|v| v.get("allow_off").and_then(|b| b.as_bool()))
        .unwrap_or(true)
}

fn save_allow_off(enabled: bool) {
    update_config_json(|obj| {
        obj.insert("allow_off".into(), serde_json::json!(enabled));
    });
}

/// Read `playback_auto_switch` from config.json (default `true`).
fn load_playback_auto_switch() -> bool {
    let Some(path) = config_path() else { return true };
    let Ok(text) = std::fs::read_to_string(&path) else { return true };
    serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|v| v.get("playback_auto_switch").and_then(|b| b.as_bool()))
        .unwrap_or(true)
}

fn save_playback_auto_switch(enabled: bool) {
    update_config_json(|obj| {
        obj.insert("playback_auto_switch".into(), serde_json::json!(enabled));
    });
}

/// Read the persisted ear-detection preference.
fn load_ear_detection() -> bool {
    let Some(path) = config_path() else { return true };
    let Ok(text) = std::fs::read_to_string(&path) else { return true };
    serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|v| v.get("ear_detection_enabled").and_then(|b| b.as_bool()))
        .unwrap_or(true)
}

fn save_ear_detection(enabled: bool) {
    update_config_json(|obj| {
        obj.insert("ear_detection_enabled".into(), serde_json::json!(enabled));
    });
}

/// Read `low_latency_mode` from config.json (default `false`).
fn load_low_latency() -> bool {
    let Some(path) = config_path() else { return false };
    let Ok(text) = std::fs::read_to_string(&path) else { return false };
    serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|v| v.get("low_latency_mode").and_then(|b| b.as_bool()))
        .unwrap_or(false)
}

fn save_low_latency(enabled: bool) {
    update_config_json(|obj| {
        obj.insert("low_latency_mode".into(), serde_json::json!(enabled));
    });
}

fn update_config_json(mutate: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>)) {
    static WRITER: Mutex<()> = Mutex::new(());
    let _guard = WRITER.lock().unwrap();
    let Some(path) = config_path() else { return };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let mut map = std::fs::read_to_string(&path)
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    mutate(&mut map);
    if let Ok(s) = serde_json::to_string_pretty(&serde_json::Value::Object(map)) {
        let _ = std::fs::write(&path, s);
    }
}

fn main() {
    // Single instance: never run two daemons over the one exclusive driver.
    unsafe {
        let name = wide("Local\\SorapodsDaemonSingleton");
        let _ = CreateMutexW(ptr::null(), 0, name.as_ptr());
        if GetLastError() == ERROR_ALREADY_EXISTS {
            return;
        }
    }

    // The data folder (log, heart-rate db, mic name). The MSI installs the exes in
    // Program Files and never creates it, so make sure it exists before logging.
    if let Ok(la) = std::env::var("LOCALAPPDATA") {
        let _ = std::fs::create_dir_all(format!("{la}\\Sorapods"));
    }
    log("=== sorapodsd start ===");
    // Stereo-Lock: persisted in config.json, applied to the bt module global so the
    // first `set_audio_connected` already enables A2DP-only (HFP forced off).
    let stereo_lock = load_stereo_lock();
    bt::set_stereo_lock(stereo_lock);
    log(&format!("stereo-lock: {stereo_lock}"));
    let (mac, dev_name) = {
        let mut found = bt::find_airpods();
        for _ in 0..20 {
            if found.is_some() {
                break;
            }
            thread::sleep(Duration::from_millis(250));
            found = bt::find_airpods();
        }
        match found {
            Some((m, n)) => (m, n),
            None => (0, "AirPods".to_string()),
        }
    };
    log(&format!("find_airpods: mac={mac:#x} name='{dev_name}'"));

    let pipe = Arc::new(micpipe::MicPipeCell::new());
    log(&format!("mic pipe opened: {}", pipe.is_open()));
    log(&format!("mic driver: {}", micpipe::driver_kind()));
    let case_meter = load_case_battery(mac);
    let mut battery = ipc::Battery::default();
    case_meter.restore(&mut battery);
    let allow_off = load_allow_off();
    let playback_auto_switch = load_playback_auto_switch();
    let experimental_routing_wanted = config_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .is_some_and(|config| config["experimental_routing"] == true);
    let routing = if experimental_routing_wanted {
        match smart_routing::Router::new() {
            Ok(r) => {
                log("routing: SDP enabled=true (startup)");
                Some(r)
            }
            Err(e) => {
                log(&format!("routing: SDP unavailable at startup, will retry when radio is ready: {e}"));
                None
            }
        }
    } else {
        None
    };
    let ear_detection_enabled = load_ear_detection();
    let low_latency_mode = load_low_latency();
    log(&format!("allow-off: {allow_off}"));
    log(&format!("playback-auto-switch: {playback_auto_switch}"));
    log(&format!("ear-detection: {ear_detection_enabled}"));
    log(&format!("low-latency: {low_latency_mode}"));
    let ctx = Ctx {
        state: Arc::new(Mutex::new(Snapshot {
            dev_name: dev_name.clone(),
            auto_mode: true,
            mic_available: pipe.is_open(),
            bridge_state: "offline".to_string(),
            stereo_lock,
            playback_auto_switch,
            experimental_routing: routing.is_some(),
            ear_detection_enabled,
            low_latency_mode,
            allow_off,
            battery,
            ..Default::default()
        })),
        clients: Arc::new(Mutex::new(Vec::new())),
        l2cap_clients: Arc::new(Mutex::new(Vec::new())),
        replay: Arc::new(Mutex::new(std::collections::HashMap::new())),
        driver_cell: Arc::new(Mutex::new(None)),
        hr_db: hrdb::HrDb::open(log),
        mic_on: Arc::new(AtomicBool::new(false)),
        auto_mode: Arc::new(AtomicBool::new(true)),
        hr_on: Arc::new(AtomicBool::new(false)),
        hr_got_sample: Arc::new(AtomicBool::new(false)),
        hr_stream_live: Arc::new(AtomicBool::new(false)),
        hr_retrying: Arc::new(AtomicBool::new(false)),
        connect_requested: Arc::new(AtomicBool::new(false)),
        wants_reconnect: Arc::new(AtomicBool::new(false)),
        pipe,
        conv_duck: Arc::new(Mutex::new(volume::ConvDuck::default())),
        pending_rename: Arc::new(Mutex::new(None)),
        anc_cmd: Arc::new(Mutex::new(None)),
        reclaiming: Arc::new(AtomicBool::new(false)),
        audio_rebuild_pending: Arc::new(AtomicBool::new(false)),
        user_disconnected: Arc::new(AtomicBool::new(false)),
        ble_awake: Arc::new(Mutex::new(None)),
        auto_attempt: Arc::new(Mutex::new(None)),
        preconnect: Arc::new(Mutex::new(preconnect::Preconnect::default())),
        preconnect_gen: Arc::new(AtomicU64::new(0)),
        preconnect_pending_gen: Arc::new(AtomicU64::new(0)),
        wear: Arc::new(AtomicU16::new(output_route::UNKNOWN)),
        case_meter: Arc::new(Mutex::new(case_meter)),
        last_reclaim: Arc::new(Mutex::new(None)),
        last_repair: Arc::new(Mutex::new(None)),
        dev_name: Arc::new(Mutex::new(dev_name.clone())),
        stereo_lock: Arc::new(AtomicBool::new(stereo_lock)),
        playback_auto_switch: Arc::new(AtomicBool::new(playback_auto_switch)),
        routing: Arc::new(Mutex::new(routing)),
        experimental_routing_wanted: Arc::new(AtomicBool::new(experimental_routing_wanted)),
        routing_sdp_gen: Arc::new(AtomicU64::new(0)),
        peer_audio_hold_target: Arc::new(AtomicU8::new(0)),
        peer_audio_hold_sent: Arc::new(Mutex::new(u8::MAX)),
        ear_detection_enabled: Arc::new(AtomicBool::new(ear_detection_enabled)),
        low_latency_mode: Arc::new(AtomicBool::new(low_latency_mode)),
        low_latency_gen: Arc::new(AtomicU64::new(0)),
        codec_switch: Arc::default(),
        bridge: Arc::new(Mutex::new(None)),
        mac,
    };

    // AirPodsBridge.Service state listener: reflect bridge_state / bridge_detail
    // live (and expose RetryBridge through ctx.bridge).
    {
        let slot = ctx.bridge.clone();
        let c = ctx.clone();
        let saw_running = Arc::new(AtomicBool::new(false));
        let was_down_after_running = Arc::new(AtomicBool::new(false));
        let svc = driver::BridgeService::start(move |state, detail| {
            {
                let mut s = c.state.lock().unwrap();
                s.bridge_state = driver::bridge_state_name(state).to_string();
                s.bridge_detail = detail;
            }
            c.push_state();
            if state != 1 {
                if saw_running.load(Ordering::Acquire) {
                    was_down_after_running.store(true, Ordering::Release);
                }
                return;
            }
            saw_running.store(true, Ordering::Release);
            let republish_sdp = was_down_after_running.swap(false, Ordering::AcqRel);
            // Sync routing SDP, shared-routing HFP control, and low-latency mode
            // whenever the bridge comes online so a service restart or wake from
            // sleep re-publishes Apple PnP SDP on the newly attached virtual radio
            // and picks up persisted preferences (Issue 01).
            let bridge = c.bridge.clone();
            let c_rec = c.clone();
            thread::spawn(move || {
                if c_rec.experimental_routing_wanted.load(Ordering::Acquire) {
                    c_rec.ensure_routing_sdp(
                        republish_sdp,
                        if republish_sdp { "bridge-restart" } else { "bridge-ready" },
                    );
                }
                c_rec.sync_routing_control();
                *c_rec.peer_audio_hold_sent.lock().unwrap() = u8::MAX;
                c_rec.sync_peer_audio_hold();
                if let Some(svc) = bridge.lock().unwrap().as_ref() {
                    let _ = svc.set_low_latency(c_rec.low_latency_mode.load(Ordering::Relaxed));
                }
                c_rec.on_bridge_running();
            });
        });
        *slot.lock().unwrap() = Some(svc);
        ctx.sync_routing_control();
    }
    if experimental_routing_wanted && ctx.routing.lock().unwrap().is_none() {
        let c = ctx.clone();
        thread::spawn(move || c.ensure_routing_sdp(false, "startup-retry"));
    }

    // Name the virtual mic after the connected device (elevated task, no UAC).
    if mac != 0 {
        rename::apply(&dev_name);
    }

    // IPC: two one-directional pipe servers (events out, commands in).
    {
        let c = ctx.clone();
        thread::spawn(move || unsafe { events_server(c) });
    }
    {
        let c = ctx.clone();
        thread::spawn(move || unsafe { cmds_server(c) });
    }
    // Raw-L2CAP proxy for the full app (Phase 3): RX (packets → app) + TX (app → driver).
    {
        let c = ctx.clone();
        thread::spawn(move || unsafe { l2cap_rx_server(c) });
    }
    {
        let c = ctx.clone();
        thread::spawn(move || unsafe { l2cap_tx_server(c) });
    }

    // BLE runs only while disconnected. Keep the case-exit debounce separate
    // from the normal mode's playback-on-arrival latch.
    if mac != 0 {
        let c = ctx.clone();
        let c_scan = ctx.clone();
        #[derive(Default)]
        struct Visit {
            connected: bool,
            logged_silent: bool,
        }
        let prox = Mutex::new(Visit::default());
        let pro1_hint = matches!(last_model_hint().as_deref(), Some("A2083" | "A2084"));
        thread::spawn(move || {
            le::watch_nearby(
                move |advert: le::ProximityData| {
                    // BLE callbacks can arrive on a WinRT worker thread; make sure
                    // COM is up before the SMTC/WASAPI probes below.
                    ensure_com_on_this_thread();

                    // Confirm new estimates even when a previous value is cached.
                    let updated = {
                        let mut s = c.state.lock().unwrap();
                        if s.connected || !compatible_model(&s, &advert)
                            || (s.model.is_empty() && pro1_hint && advert.model_id != 0x200e)
                        {
                            return;
                        }
                        c.case_meter.lock().unwrap().nearby(&mut s.battery, &advert, case_battery::now())
                    };
                    if updated {
                        log("battery: refreshed case estimate from BLE");
                        c.push_state();
                    }

                    let now = Instant::now();
                    let awake = advert.lid_open || !advert.both_in_case;

                    // 2) Record the latest BLE liveness + awake state. The
                    //    playback watcher consults this before paging the buds.
                    let prev_awake = {
                        let mut g = c.ble_awake.lock().unwrap();
                        g.replace((now, awake))
                    };

                    if awake && !prev_awake.is_some_and(|(last, active)| active
                        && now.saturating_duration_since(last) < Duration::from_secs(45))
                    {
                        log(&format!("output: nearby awake lid_open={} both_in_case={}", advert.lid_open, advert.both_in_case));
                    }
                    // 3) Probe this host's own playback. Both probes need COM (done
                    //    above). `pc_playing` is the broad "is the PC using audio at
                    //    all" test: real sound, a live SMTC session, or our mic.
                    let mic = c.mic_on.load(Ordering::Relaxed);
                    let audible = volume::any_render_audible();
                    // The experimental route only requests a silent connection.
                    // An idle browser with stale SMTC state must not block it.
                    let experimental = c.state.lock().unwrap().experimental_routing;
                    let smtc = !experimental && media::is_playing();
                    let pc_playing = audible || smtc || mic;
                    let pc_silent = !audible && !smtc && !mic;

                    // 4) Visit-edge bookkeeping + the connect decision.
                    let mut p = prox.lock().unwrap();
                    // A >45 s gap since the last advertisement means they went away.
                    // Re-arm so their next appearance can auto-switch again, and (if
                    // they returned awake) forget a previous manual disconnect — an
                    // old "stay off" must not permanently seal every future case-open.
                    let reappeared = prev_awake.is_some_and(|(last, _)|
                        now.saturating_duration_since(last) > Duration::from_secs(45));
                    if reappeared {
                        p.connected = false;
                        p.logged_silent = false;
                    }
                    if reappeared && awake {
                        c.user_disconnected.store(false, Ordering::Relaxed);
                    }
                    if advert.both_in_case && c.cancel_delayed_preconnect(true) {
                        log("routing: cancelled pending preconnect (buds returned to case)");
                    }
                    let connect_requested = c.connect_requested.load(Ordering::Relaxed);
                    let user_disconnected = c.user_disconnected.load(Ordering::Relaxed);
                    let (connected, experimental, enabled, request) = {
                        let state = c.state.lock().unwrap();
                        // Commit the event under the same state lock as the
                        // bridge transition so running cannot miss a deferred edge.
                        let request = observe_preconnect(
                            &mut c.preconnect.lock().unwrap(), now, &state, &advert,
                            pc_silent, connect_requested, user_disconnected,
                        );
                        (state.connected, state.experimental_routing, state.playback_auto_switch, request)
                    };
                    if request {
                        drop(p);
                        log(&format!(
                            "routing: preconnect trigger lid_open={} both_in_case={} has_case={} — yielding {}ms for phone",
                            advert.lid_open,
                            advert.both_in_case,
                            advert.case.is_some(),
                            PRECONNECT_PHONE_HEAD_START.as_millis(),
                        ));
                        c.schedule_delayed_preconnect(PRECONNECT_PHONE_HEAD_START);
                        return;
                    }
                    if !p.logged_silent && pc_silent && experimental && enabled {
                        log(&format!("routing: proximity both_in_case={} charging_left={} charging_right={}",
                            advert.both_in_case, advert.left_charging, advert.right_charging));
                    }
                    if pc_silent {
                        let woke = awake && !prev_awake.is_some_and(|(_, a)| a);
                        if !p.logged_silent || woke {
                            log(if experimental && enabled {
                                "ble: PC silent, waiting for case exit"
                            } else {
                                "ble: PC silent, playback required for connection"
                            });
                            p.logged_silent = true;
                        }
                        return;
                    }

                    if !p.connected && !experimental && enabled
                        && should_ble_auto_connect(
                            pc_playing,
                            connected,
                            connect_requested,
                            user_disconnected,
                            awake,
                        )
                    {
                        p.connected = true;
                        drop(p);
                        c.connect_requested.store(true, Ordering::Relaxed);
                        audio_request(c.mac, true, "ble-playback-auto");
                        log("ble: AirPods nearby while PC is playing → auto-connecting");
                    }
                },
                // Only scan while idle (disconnected) — no BLE radio during audio.
                move || {
                    let connected = c_scan.state.lock().unwrap().connected;
                    !connected && c_scan.auto_attempt.lock().unwrap()
                        .is_none_or(|a| a.needs_scan(Instant::now()))
                },
            );
        });
    }

    // AAP session + auto-activate poll (only if we have a paired device).
    if mac != 0 {
        {
            let c = ctx.clone();
            thread::spawn(move || run_receiver(c));
        }
        {
            let c = ctx.clone();
            thread::spawn(move || poll_mic(c));
        }
    }
    // Volume poller: keep the Snapshot's volume/mute fresh (the daemon owns
    // volume) so the tray renders it — runs regardless of a paired device.
    {
        let c = ctx.clone();
        thread::spawn(move || {
            volume::init();
            media::init(); // SMTC probe for the playback-driven switch (this thread is MTA)
            // Wake the AirPods whenever playback STARTS on this host.
            //
            // The failure this prevents leaves no trace: on 2026-08-31 the sound
            // died for ten and a half minutes with the AAP channel at Ok(2) every
            // second, the Bluetooth device connected and the endpoint OK — nothing
            // to detect, anywhere. What brought it back was poking the buds with an
            // AAP command and restarting the video.
            //
            // So instead of detecting the fault we pre-empt it: on the transition
            // from silence to playing, re-assert the noise mode the buds are
            // already in. That is a write they acknowledge, it changes nothing
            // audible, and it is exactly the poke that worked by hand. It fires
            // only on the edge (not while audio keeps playing) and is rate-limited,
            // so a normal listening session sends one packet, not a stream of them.
            let mut was_playing = false;
            let mut last_sound: Option<Instant> = None;
            let mut last_wake = Instant::now() - Duration::from_secs(60);
            // Rising-edge latch for the auto-switch diagnostic below: was the PC
            // audible while disconnected on the previous tick? Lets us log a
            // silence→audible edge exactly once whenever the switch did NOT fire.
            let mut was_pc_audible_disc = false;
            // Playback-driven smart switch (macOS-like). The counter state lives
            // here; the whole policy is in `SwitchState` so it can be unit-tested.
            let mut output = output_route::Output::default();
            let mut switch = SwitchState::new();
            let mut last_volume = Instant::now() - Duration::from_secs(1);
            let mut paused_player: Option<(Instant, media::Paused)> = None;
            loop {
                let tick_start = Instant::now();
                let experimental = c.state.lock().unwrap().experimental_routing;
                // ---- Playback/silence driven auto-switch ----
                if c.mac != 0 {
                    let activity = volume::render_activity();
                    let audible = activity != volume::RenderActivity::Silent;
                    let mic = c.mic_on.load(Ordering::Relaxed);
                    let playing_for_switch = audible || mic;
                    let now = Instant::now();
                    let connected = c.state.lock().unwrap().connected;
                    if experimental && audible && !was_playing {
                        log(&format!("routing: PC audible while {} (meter={activity:?})",
                            if connected { "connected" } else { "disconnected" }));
                    }
                    if experimental && !connected && c.connect_requested.load(Ordering::Relaxed) {
                        // A failed AAP open can span the entire short ACL lifetime.
                        // Sample independently of the receiver, only during auto-connect.
                        let attempt = *c.auto_attempt.lock().unwrap();
                        if let Some(a) = attempt.filter(|a| !a.saw_link && !a.retried) {
                            if bt::is_connected(c.mac) {
                                if let Some(current) = c.auto_attempt.lock().unwrap().as_mut() {
                                    if current.started == a.started { current.saw_link = true; }
                                }
                            }
                        }
                    }
                    let wear = c.wear.load(Ordering::Acquire);
                    let cased = experimental && wear == output_route::CASE;
                    // An endpoint swap or a meter dropout is not a fresh play.
                    // Don't send an ANC wake into a stream that just started.
                    let real_start = wake_after_silence(experimental, last_sound, now);
                    if audible { last_sound = Some(now); }
                    if connected && !cased && real_start && audible && !was_playing && !c.routing_peer()
                        && last_wake.elapsed() >= Duration::from_secs(3) {
                        let mode = c.state.lock().unwrap().anc;
                        if mode != 0 {
                            if let Some(drv) = c.driver_cell.lock().unwrap().clone() {
                                let _ = drv.send(&aap::anc_command(mode));
                                last_wake = now;
                            }
                        }
                    }
                    was_playing = audible;
                    let ble_awake = *c.ble_awake.lock().unwrap();
                    let input = TickInput {
                        connected,
                        connect_requested: c.connect_requested.load(Ordering::Relaxed),
                        user_disconnected: c.user_disconnected.load(Ordering::Relaxed),
                        playing_for_switch,
                        playback_auto_switch: c.playback_auto_switch.load(Ordering::Relaxed),
                        ble_awake,
                        now,
                    };
                    let d = switch.tick(&input);
                    let enabled = experimental && input.playback_auto_switch && !input.user_disconnected;
                    let can_accept_output = enabled && audible && !mic && wear == output_route::OUT;
                    let (remote, accepted) = c.routing.lock().unwrap().as_mut()
                        .filter(|_| connected)
                        .map(|r| (
                            r.session.remote(),
                            can_accept_output && r.session.take_local_ack(now),
                        ))
                        .unwrap_or_default();
                    if accepted {
                        output.local_claim_accepted(now);
                    }
                    output.tick(c.mac, connected, wear, enabled, audible, mic || remote, now);
                    if experimental && connected && input.connect_requested && !input.user_disconnected {
                        // Do not synchronously query a media player when no action
                        // depends on it (in the case or continuous local sound).
                        let smtc = !cased && (!audible || remote) && c.routing_peer() && media::is_playing();
                        use smart_routing::Action;
                        let (action, claim_list, claim_was_remote, recover, recover_list, brief_wake, brief_list) = c.routing.lock().unwrap().as_mut().map(|router| {
                            if paused_player.as_ref().is_some_and(|(k, _)| !router.session.holds_player(*k)) {
                                paused_player = None;
                            }
                            let was_remote = router.session.remote();
                            let action = if cased {
                                router.session.in_case()
                            } else {
                                router.session.tick(now, audible, smtc, mic, input.playback_auto_switch)
                            };
                            let claim_list = if action == Action::Claim {
                                router.session.priority(now, true)
                            } else {
                                None
                            };
                            let recover = !cased
                                && action == Action::Wait
                                && router.session.take_stuck_claim_recovery(
                                    now,
                                    audible,
                                    mic,
                                    input.playback_auto_switch,
                                );
                            let recover_list = if recover {
                                router.session.priority(now, false)
                            } else {
                                None
                            };
                            let brief_wake = !cased
                                && action == Action::Wait
                                && !recover
                                && router.session.take_brief_remote_wake(
                                    now,
                                    audible,
                                    mic,
                                    input.playback_auto_switch,
                                );
                            let brief_list = if brief_wake {
                                router.session.priority(now, true)
                            } else {
                                None
                            };
                            (Some(action), claim_list, was_remote, recover, recover_list, brief_wake, brief_list)
                        }).unwrap_or((None, None, false, false, None, false, None));
                        match action {
                            Some(Action::Claim) => {
                                paused_player = None;
                                if let Some(drv) = c.driver_cell.lock().unwrap().clone() {
                                    smart_routing::send(&drv, &aap::control_command(6, 1), "PC playback claim");
                                    if let Some(packet) = claim_list {
                                        smart_routing::send(&drv, &packet, "priority list");
                                    }
                                }
                                // Only wake a peer-suspended A2DP stream when the phone is
                                // already Idle/not streaming; while Remote is still active, let
                                // AAP Claim + 0x14 pause the phone first so idle-after-claim sends
                                // one clean AVDTP START once AirPods releases the phone's stream.
                                // When Idle, delay claim-wake by 60 ms so AAP Claim + 0x14 reach
                                // AirPods first (and 0x2E hosts-wake fires immediately if faster).
                                if claim_was_remote {
                                    log("routing: deferring A2DP wake until phone releases stream (Remote -> Idle)");
                                } else {
                                    restart_a2dp_via_bridge_delayed(
                                        &c,
                                        "claim-wake",
                                        false,
                                        Duration::from_millis(60),
                                    );
                                }
                            }
                            Some(Action::Pause(key)) => {
                                paused_player = media::pause_for_handoff().map(|p| (key, p));
                                log(&format!("routing: paused player={}", paused_player.is_some()));
                            }
                            Some(Action::Resume(key)) => {
                                let resumed = paused_player.take().is_some_and(|(k, p)| k == key && p.resume());
                                log(&format!("routing: resumed player={resumed}"));
                                if resumed {
                                    restart_a2dp_via_bridge(&c, "resume-wake", false);
                                }
                            }
                            _ => {}
                        }
                        if recover {
                            log("routing: PC claim stuck in Idle past 1.2s — restarting A2DP and retrying claim");
                            if let Some(drv) = c.driver_cell.lock().unwrap().clone() {
                                smart_routing::send(&drv, &aap::control_command(6, 1), "PC playback claim (recovery)");
                                if let Some(packet) = recover_list {
                                    smart_routing::send(&drv, &packet, "priority list");
                                }
                            }
                            restart_a2dp_via_bridge(&c, "stuck-claim", true);
                        } else if brief_wake {
                            log("routing: brief phone interruption ended while PC audible — waking held A2DP");
                            if let Some(drv) = c.driver_cell.lock().unwrap().clone() {
                                smart_routing::send(&drv, &aap::control_command(6, 1), "PC playback claim (brief-remote)");
                                if let Some(packet) = brief_list {
                                    smart_routing::send(&drv, &packet, "priority list");
                                }
                            }
                            restart_a2dp_via_bridge(&c, "brief-remote-wake", false);
                        }
                    } else {
                        paused_player = None;
                    }
                    c.sync_peer_audio_hold();
                    // Rising-edge diagnostic: the PC just became audible while
                    // disconnected, yet no auto-switch fired. Log once per
                    // silence→audible edge so daemon.log shows why nothing happened
                    // (connect already requested / user asked to stay off / buds not
                    // awake / cooldown …).
                    let pc_audible_disc = !connected && playing_for_switch;
                    if pc_audible_disc && !was_pc_audible_disc && !d.switch_to_pc {
                        let ble = match ble_awake {
                            Some((_, awake)) => format!("{awake}"),
                            None => "none".to_string(),
                        };
                        log(&format!(
                            "auto-switch: PC audible while disconnected (connect_req={} user_disc={} ble_awake={})",
                            input.connect_requested, input.user_disconnected, ble
                        ));
                    }
                    was_pc_audible_disc = pc_audible_disc;
                    if d.switch_to_pc {
                        c.request_auto_connection(false);
                    }
                }

                // Flush a settled rename into a confirmation overlay.
                let ready = {
                    let mut p = c.pending_rename.lock().unwrap();
                    match p.as_ref() {
                        Some((_, t)) if t.elapsed() >= Duration::from_millis(900) => p.take(),
                        _ => None,
                    }
                };
                if let Some((name, _)) = ready {
                    c.overlay(&format!("Renamed to “{name}”"));
                }
                if last_volume.elapsed() >= Duration::from_millis(500) {
                    let expired = {
                        let mut s = c.state.lock().unwrap();
                        let connected = s.connected;
                        c.case_meter.lock().unwrap().expire(&mut s.battery, connected, case_battery::now())
                    };
                    if expired { c.push_state(); }
                    c.sync_volume();
                    last_volume = Instant::now();
                }
                thread::sleep(PLAYBACK_POLL.saturating_sub(tick_start.elapsed()));
            }
        });
    }

    log("threads spawned; serving events + cmds pipes");
    loop {
        thread::sleep(Duration::from_secs(3600));
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ble_awake_recently, should_ble_auto_connect, utc_timestamp, SwitchConfig, SwitchState,
        TickInput,
    };
    use std::time::{Duration, Instant};

    #[test]
    fn utc_timestamp_is_iso8601() {
        assert_eq!(utc_timestamp(Duration::from_secs(0)), "1970-01-01T00:00:00.000Z");
        assert_eq!(utc_timestamp(Duration::from_secs(951_782_400)), "2000-02-29T00:00:00.000Z");
        assert_eq!(utc_timestamp(Duration::from_millis(1_790_705_162_071)), "2026-09-29T18:06:02.071Z");
        assert_eq!(utc_timestamp(Duration::from_secs(1_798_761_599)), "2026-12-31T23:59:59.000Z");
    }

    // ---- Playback-driven smart switch: pure-logic coverage -----------------

    const TICK: Duration = super::PLAYBACK_POLL;

    fn cfg() -> SwitchConfig {
        SwitchConfig::default()
    }

    /// A disconnected-tick input, with the flags most tests leave at their zeroed
    /// values spelled explicitly.
    fn disc(
        now: Instant,
        ble: Option<(Instant, bool)>,
        playing_for_switch: bool,
    ) -> TickInput {
        TickInput {
            connected: false,
            connect_requested: false,
            user_disconnected: false,
            playing_for_switch,
            playback_auto_switch: true,
            ble_awake: ble,
            now,
        }
    }

    /// A connected-tick input.
    fn conn(
        now: Instant,
        playing_for_switch: bool,
    ) -> TickInput {
        TickInput {
            connected: true,
            connect_requested: true,
            user_disconnected: false,
            playing_for_switch,
            playback_auto_switch: true,
            ble_awake: None,
            now,
        }
    }

    #[test]
    fn short_game_connection_can_retry_only_once_and_only_while_nearby() {
        let t = Instant::now();
        for passive in [false, true] {
            let mut a = super::AutoAttempt::new(passive, t);
            assert!(a.retry(t, true, false, false).is_none());
            assert!(a.retry(t, true, true, false).is_some());
            a.saw_link = true;
            assert!(a.retry(t, false, true, true).is_none());
            let second = a.retry(t + 2*TICK, true, false, false).unwrap();
            assert_eq!(second.passive, passive);
            assert!(!second.saw_link);
            assert!(second.retry(t + 3*TICK, true, true, true).is_none());
        }
    }

    #[test]
    fn continuous_game_rearms_after_casing_but_not_after_phone_handoff() {
        let t = Instant::now();
        let mut switch = SwitchState::new();
        switch.tick(&conn(t, true));
        for i in 1..6 {
            assert!(!switch.tick(&disc(t + TICK*i, Some((t, true)), true)).switch_to_pc);
        }
        let closed = t + TICK*6;
        assert!(!switch.tick(&disc(closed, Some((closed, false)), true)).switch_to_pc);
        let open = t + TICK*10;
        assert!(switch.tick(&disc(open, Some((open, true)), true)).switch_to_pc);
    }

    #[test]
    fn game_already_audible_connects_when_buds_appear() {
        let mut state = SwitchState::new();
        let start = Instant::now();
        for tick in 0..12 {
            assert!(!state.tick(&disc(start + TICK*tick, None, true)).switch_to_pc);
        }
        let now = start + TICK*12;
        assert!(state.tick(&disc(now, Some((now, true)), true)).switch_to_pc);
        assert!(!state.tick(&disc(now + TICK, Some((now, true)), true)).switch_to_pc);
    }

    #[test]
    fn failed_automatic_page_cannot_block_case_exit_twelve_seconds_later() {
        let start = Instant::now();
        for passive in [false, true] {
            let attempt = super::AutoAttempt::new(passive, start);
            assert!(!attempt.expired(start + Duration::from_millis(5200)));
            assert!(attempt.expired(start + Duration::from_millis(5500)));
            assert!(attempt.expired(start + Duration::from_secs(12)));
        }
    }

    #[test]
    fn short_meter_gaps_do_not_wake_a_playing_headset() {
        let t = std::time::Instant::now();
        assert!(super::wake_after_silence(true, None, t));
        for ms in [120, 240, 360, 480] {
            let now = t + std::time::Duration::from_millis(ms);
            assert!(!super::wake_after_silence(true, Some(t), now));
            assert!(super::wake_after_silence(false, Some(t), now));
        }
        assert!(super::wake_after_silence(true, Some(t), t + std::time::Duration::from_secs(1)));
    }

    #[test]
    fn automatic_page_pauses_ble_scanning_until_expired() {
        let t = std::time::Instant::now();
        for passive in [false, true] {
            let page = super::AutoAttempt::new(passive, t);
            assert!(!page.needs_scan(t));
            assert!(page.needs_scan(t + std::time::Duration::from_secs(6)));
        }
    }

    #[test]
    fn preconnection_respects_user_intent_and_avoids_duplicate_requests() {
        let mut state = super::Snapshot {
            model: "A2084".into(),
            experimental_routing: true,
            playback_auto_switch: true,
            ..Default::default()
        };
        let advert = super::le::ProximityData { model_id: 0x200e, ..Default::default() };
        let can = |s: &super::Snapshot, silent, pending, manual| {
            super::may_preconnect(s, &advert, silent, pending, manual)
        };
        assert!(can(&state, true, false, false));
        assert!(!can(&state, false, false, false));
        assert!(!can(&state, true, true, false));
        assert!(!can(&state, true, false, true));
        assert!(!super::may_preconnect(&state, &Default::default(), true, false, false));
        state.connected = true;
        assert!(!can(&state, true, false, false));
        state.connected = false;
        state.experimental_routing = false;
        assert!(!can(&state, true, false, false));
        state.experimental_routing = true;
        state.playback_auto_switch = false;
        assert!(!can(&state, true, false, false));
    }

    #[test]
    fn ble_case_exit_then_playback_fallback_after_failed_preconnect() {
        let start = Instant::now();
        let mut data = [0u8; 27];
        data[..9].copy_from_slice(&[7, 25, 1, 0x0e, 0x20, 0x24, 0x99, 0x36, 0]);
        let in_case = super::le::parse_proximity(&data).unwrap();
        let mut detector = super::preconnect::Preconnect::default();
        // Lid open while both buds are still in the case must NOT steal Slot #1 ahead of iPhone.
        assert!(!detector.observe(start, &in_case, true));
        assert!(!detector.observe(start + TICK, &in_case, true));
        data[5] = 0x20;
        data[7] = 0x26; // Left bud out, right still charging.
        let out = super::le::parse_proximity(&data).unwrap();
        // First real case-exit frame triggers preconnect once.
        assert!(detector.observe(start + 2*TICK, &out, true));
        assert!(!detector.observe(start + 3*TICK, &out, true));
        assert!(!detector.failed(start + Duration::from_millis(5500)));
        assert!(!detector.failed(start + Duration::from_secs(11)));
        let mut switch = SwitchState::new();
        let ble = Some((start + 3*TICK, true));
        let mut i = disc(start + 4*TICK, ble, true);
        i.connect_requested = true;
        assert!(!switch.tick(&i).switch_to_pc);
        assert!(!switch.tick(&disc(start + Duration::from_secs(12), ble, true)).switch_to_pc);
        assert!(switch.tick(&disc(start + Duration::from_secs(12) + TICK, ble, true)).switch_to_pc);
    }

    #[test]
    fn delayed_preconnect_guard_respects_cancellation_and_state() {
        assert!(super::should_fire_delayed_preconnect(
            5, 5, false, false, true, true, true, false, false, false, false, true
        ));
        // Superseded generation (cancelled by return-to-case / playback / manual action).
        assert!(!super::should_fire_delayed_preconnect(
            5, 6, false, false, true, true, true, false, false, false, false, true
        ));
        // Already connected (daemon or OS).
        assert!(!super::should_fire_delayed_preconnect(
            5, 5, true, false, true, true, true, false, false, false, false, true
        ));
        assert!(!super::should_fire_delayed_preconnect(
            5, 5, false, true, true, true, true, false, false, false, false, true
        ));
        // Routing/auto-switch disabled or bridge not running.
        assert!(!super::should_fire_delayed_preconnect(
            5, 5, false, false, false, true, true, false, false, false, false, true
        ));
        assert!(!super::should_fire_delayed_preconnect(
            5, 5, false, false, true, false, true, false, false, false, false, true
        ));
        assert!(!super::should_fire_delayed_preconnect(
            5, 5, false, false, true, true, false, false, false, false, false, true
        ));
        // Connect already requested, user disconnected, PC audible/mic, or buds not awake.
        assert!(!super::should_fire_delayed_preconnect(
            5, 5, false, false, true, true, true, true, false, false, false, true
        ));
        assert!(!super::should_fire_delayed_preconnect(
            5, 5, false, false, true, true, true, false, true, false, false, true
        ));
        assert!(!super::should_fire_delayed_preconnect(
            5, 5, false, false, true, true, true, false, false, true, false, true
        ));
        assert!(!super::should_fire_delayed_preconnect(
            5, 5, false, false, true, true, true, false, false, false, true, true
        ));
        assert!(!super::should_fire_delayed_preconnect(
            5, 5, false, false, true, true, true, false, false, false, false, false
        ));
    }

    /// Normal mode still needs local playback.
    #[test]
    fn silent_pc_ble_nearby_does_not_auto_connect_in_normal_mode() {
        // The BLE auto-connect gate itself: silent PC ⇒ never connect.
        assert!(
            !should_ble_auto_connect(false, false, false, false, /* awake */ true),
            "a silent PC must never auto-connect, even with the buds awake nearby"
        );
        // ...and the switch state machine agrees across many silent ticks.
        let base = Instant::now();
        let ble = Some((base, true));
        let mut st = SwitchState::with_config(cfg());
        let mut switches = 0;
        for i in 1..=20u64 {
            let d = st.tick(&disc(base + TICK * i as u32, ble, false));
            if d.switch_to_pc {
                switches += 1;
            }
        }
        assert_eq!(switches, 0, "silent PC must never auto-switch itself");
    }

    /// Test 2 — two audible ticks with the buds awake swap to the PC and disarm.
    #[test]
    fn audible_streak_switches_to_pc_and_disarms() {
        let base = Instant::now();
        let ble = Some((base, true));
        let mut st = SwitchState::with_config(cfg());
        let mut switches = 0;
        for i in 1..=2u64 {
            let d = st.tick(&disc(base + TICK * i as u32, ble, true));
            if d.switch_to_pc {
                switches += 1;
            }
        }
        assert_eq!(switches, 1, "exactly one switch after 2 audible ticks");
        assert!(!st.switch_armed, "must disarm after switching");
        // Continuing the same playback must NOT page the buds again.
        for i in 3..=12u64 {
            let d = st.tick(&disc(base + TICK * i as u32, ble, true));
            assert!(!d.switch_to_pc, "a disarmed switch must not re-fire mid-playback");
        }
    }

    /// Test 3 — after the PC goes silent the switch re-arms and a *new*
    /// playback is allowed to switch again.
    #[test]
    fn silence_rearms_and_allows_another_switch() {
        let base = Instant::now();
        let ble = Some((base, true));
        let mut st = SwitchState::with_config(cfg());
        let mut i = 0u64;

        // First switch.
        let mut first = 0;
        while first == 0 {
            i += 1;
            let d = st.tick(&disc(base + TICK * i as u32, ble, true));
            if d.switch_to_pc {
                first += 1;
            }
        }
        assert_eq!(first, 1);
        assert!(!st.switch_armed);

        // 6 silent ticks → re-arm.
        for _ in 0..6 {
            i += 1;
            let d = st.tick(&disc(base + TICK * i as u32, ble, false));
            assert!(!d.switch_to_pc);
        }
        assert!(st.switch_armed, "6 silent ticks must re-arm the switch");

        // Advance past the cooldown while still silent.
        while base + TICK * (i as u32) < base + Duration::from_secs(25) {
            i += 1;
            let _ = st.tick(&disc(base + TICK * i as u32, ble, false));
        }

        // A fresh playback now switches again.
        let mut second = 0;
        for _ in 0..2 {
            i += 1;
            let d = st.tick(&disc(base + TICK * i as u32, ble, true));
            if d.switch_to_pc {
                second += 1;
            }
        }
        assert_eq!(second, 1, "after a real silence a new playback must re-trigger");
    }

    /// Test 4 — cased buds (awake=false) or a stale (>180 s) advert block paging.
    #[test]
    fn ble_cased_or_stale_blocks_switch() {
        let base = Instant::now();

        // (a) lid closed / both in case (awake = false) while playing.
        let mut st = SwitchState::with_config(cfg());
        let mut switches = 0;
        for i in 1..=10u64 {
            let now = base + TICK * i as u32;
            let d = st.tick(&disc(now, Some((now, false)), true));
            if d.switch_to_pc {
                switches += 1;
            }
        }
        assert_eq!(switches, 0, "cased buds must not be paged even while playing");

        // (b) last advert is > 180 s old (buds not provably nearby).
        let base2 = Instant::now();
        let advert_at = base2;
        let mut st2 = SwitchState::with_config(cfg());
        let mut switches2 = 0;
        for i in 1..=10u64 {
            let now = base2 + Duration::from_secs(200) + TICK * i as u32;
            let d = st2.tick(&disc(now, Some((advert_at, true)), true));
            if d.switch_to_pc {
                switches2 += 1;
            }
        }
        assert_eq!(switches2, 0, "a stale advert must not authorize paging the buds");

        // Helper sanity.
        assert!(ble_awake_recently(Some((base2, true)), base2 + Duration::from_secs(10), Duration::from_secs(180)));
        assert!(!ble_awake_recently(Some((base2, true)), base2 + Duration::from_secs(200), Duration::from_secs(180)));
        assert!(!ble_awake_recently(Some((base2, false)), base2, Duration::from_secs(180)));
        assert!(!ble_awake_recently(None, base2, Duration::from_secs(180)));
    }

    #[test]
    fn pause_keeps_the_link_indefinitely() {
        let base = Instant::now();
        let mut st = SwitchState::new();
        for tick in 0..30000 {
            let decision = st.tick(&conn(base + TICK * tick, tick == 0));
            assert!(!decision.switch_to_pc);
            assert!(st.was_connected);
        }
    }

    /// Test 7 — when `playback_auto_switch` is false, PC playback must NOT pull
    /// the AirPods back automatically.
    #[test]
    fn playback_auto_switch_disabled_never_switches() {
        let base = Instant::now();
        let ble = Some((base, true));
        let mut st = SwitchState::with_config(cfg());
        let mut switches = 0;
        for i in 1..=10u64 {
            let mut input = disc(base + TICK * i as u32, ble, true);
            input.playback_auto_switch = false;
            if st.tick(&input).switch_to_pc {
                switches += 1;
            }
        }
        assert_eq!(switches, 0, "disabled playback auto-switch must never pull buds");
    }

    /// Test 8 — after disconnecting while PC is silent, switch arms immediately so
    /// the next PC playback pulls the buds back without a rearm wait; disconnecting
    /// mid-playback disarms so we don't fight the phone.
    #[test]
    fn disconnect_rearm_depends_on_whether_pc_was_playing() {
        let base = Instant::now();
        let ble = Some((base, true));
        let mut st = SwitchState::with_config(cfg());

        // Connected while silent, then disconnected while silent → armed immediately.
        let _ = st.tick(&conn(base + TICK, false));
        let _ = st.tick(&disc(base + TICK * 2, ble, false));
        assert!(st.switch_armed, "silent disconnect should arm immediately");

        // Connected while playing, then disconnected mid-playback → disarmed.
        let _ = st.tick(&conn(base + TICK * 3, false));
        let d = st.tick(&disc(base + TICK * 4, ble, true));
        assert!(!st.switch_armed, "mid-playback disconnect must disarm to avoid fighting phone");
        assert!(!d.switch_to_pc);
    }

    /// Issue 01 — preconnect waits while bridge is starting/offline, and
    /// AutoAttempt retries once if an unavailable BT audio device later sees
    /// bridge recovery while buds are nearby.
    #[test]
    fn issue01_bridge_not_ready_blocks_preconnect_and_recovery_retries_once() {
        let mut state = super::Snapshot {
            model: "A2084".into(),
            experimental_routing: true,
            playback_auto_switch: true,
            bridge_state: "starting".into(),
            ..Default::default()
        };
        let advert = super::le::ProximityData {
            model_id: 0x200e, lid_open: true, left: Some(90), ..Default::default()
        };
        let t = Instant::now();
        for phase in ["starting", "offline", "running"] {
            state.bridge_state = phase.into();
            let mut pre = super::preconnect::Preconnect::default();
            assert_eq!(
                super::observe_preconnect(&mut pre, t, &state, &advert, true, false, false),
                phase == "running"
            );
            assert_eq!(pre.take_deferred(t + TICK, true), phase != "running");
            assert!(!pre.take_deferred(t + TICK, true));
        }
        let mut a = super::AutoAttempt::new(true, t);
        a.device_unavailable = true;
        // Without bridge recovery, passive silent failure does not blindly loop.
        assert!(a.retry(t + TICK, true, false, false).is_none());
        // Once bridge recovers while nearby, allow exactly one retry.
        a.bridge_recovered = true;
        assert!(a.retry(t + TICK, false, false, false).is_none(), "not nearby -> no retry");
        let recovered = super::AutoAttempt::start(true, t, true);
        assert!(recovered.retry(t + TICK, true, true, true).is_none());
        let second = a.retry(t + TICK, true, false, false).expect("one recovery retry");
        assert!(second.retried);
        assert!(second.retry(t + 2 * TICK, true, false, false).is_none(), "never retry twice");
    }

    /// Issue 03 — single bud worn while the other sits in the case must NOT be
    /// treated as "both returned to case" on disconnect, whereas both buds in
    /// the case MUST re-arm auto-connect for a continuous game.
    #[test]
    fn issue03_single_bud_in_case_on_disconnect_does_not_rearm_continuous_game() {
        use super::aap::EarStatus::*;
        use super::output_route::{CASE, OUT, UNKNOWN};

        assert!(!super::returned_to_case_on_disconnect([InEar, InCase], OUT));
        assert!(!super::returned_to_case_on_disconnect([InCase, OutOfEar], OUT));
        assert!(!super::returned_to_case_on_disconnect([InEar, InCase], CASE));
        assert!(super::returned_to_case_on_disconnect([InCase, InCase], CASE));
        assert!(super::returned_to_case_on_disconnect([InCase, InCase], UNKNOWN));
        assert!(super::returned_to_case_on_disconnect([Disconnected, Disconnected], CASE));

        // End-to-end SwitchState check: continuous game stays disarmed when
        // single bud remained worn and phone took over.
        let t = Instant::now();
        let mut sw = SwitchState::new();
        sw.tick(&conn(t, true));
        // Disconnect while single-ear worn -> ble_awake is NOT forced to false.
        let returned = super::returned_to_case_on_disconnect([InEar, InCase], OUT);
        assert!(!returned);
        for i in 1..=5 {
            assert!(!sw.tick(&disc(t + TICK * i, Some((t + TICK * i, true)), true)).switch_to_pc);
        }
        // Now both buds truly go into the case -> ble_awake becomes false -> re-arms!
        assert!(super::returned_to_case_on_disconnect([InCase, InCase], CASE));
        assert!(!sw.tick(&disc(t + TICK * 6, Some((t + TICK * 6, false)), true)).switch_to_pc);
        assert!(sw.tick(&disc(t + TICK * 7, Some((t + TICK * 7, true)), true)).switch_to_pc);
    }

    /// Issue 06 — stale low-latency reconnect tasks must abort on manual
    /// disconnect or when a newer toggle supersedes them.
    #[test]
    fn issue06_codec_reconnect_aborts_on_disconnect_or_newer_toggle() {
        assert!(super::should_run_codec_reconnect(3, 3, false, true));
        // Manual disconnect during the 1.5 s delay.
        assert!(!super::should_run_codec_reconnect(3, 4, true, false));
        assert!(!super::should_run_codec_reconnect(3, 3, true, true));
        assert!(!super::should_run_codec_reconnect(3, 3, false, false));
        // Rapid consecutive toggles: older generation 3 superseded by 4.
        assert!(!super::should_run_codec_reconnect(3, 4, false, true));
        assert!(super::should_run_codec_reconnect(4, 4, false, true));
    }
}

#[cfg(test)]
mod codec_switch_tests {
    use super::CodecSwitch;

    #[test]
    fn issue06_cancel_before_disconnect_preserves_original_link() {
        let mut s = CodecSwitch::default();
        s.queue(false, true);
        assert!(s.needs_disconnect(true));
        s.queue(true, true);
        assert!(!s.needs_disconnect(false));
        s.finish_write(false);
        assert!(!s.restoring);
    }

    #[test]
    fn issue06_after_disconnect_latest_toggle_inherits_one_reconnect() {
        let mut s = CodecSwitch::default();
        s.queue(false, true);
        s.finish_write(true);
        for connected in [true, false] {
            s.queue(true, connected);
            assert!(!s.needs_disconnect(false));
            s.finish_write(false);
        }
        assert!(std::mem::take(&mut s.restoring));
        assert!(!s.restoring);
    }

    #[test]
    fn visible_multipoint_hosts_filters_disconnected_and_pending_peers() {
        let pc = 0x4c5f70863ac5u64;
        let phone = 0x5cadba9550e7u64;
        let radios = [pc];

        // Single-host: phone is known/disconnected (00 01), only PC is connected (02 07).
        let single = super::visible_multipoint_hosts(&[(phone, [0x00, 0x01]), (pc, [0x02, 0x07])], &radios);
        assert_eq!(single, vec![(pc, [0x02, 0x07])]);

        // Transient pending peer (01 01) before dual-host is confirmed (or evicted with 0x14).
        let pending = super::visible_multipoint_hosts(&[(phone, [0x01, 0x01]), (pc, [0x02, 0x07])], &radios);
        assert_eq!(pending, vec![(pc, [0x02, 0x07])]);

        // True simultaneous dual-host (02 / 02): both PC and phone appear.
        let dual = super::visible_multipoint_hosts(&[(phone, [0x02, 0x07]), (pc, [0x02, 0x01])], &radios);
        assert_eq!(dual, vec![(phone, [0x02, 0x07]), (pc, [0x02, 0x01])]);

        // Local radio stays visible even during local transition flags, and still works if local_radios is empty.
        let local_trans = super::visible_multipoint_hosts(&[(pc, [0x01, 0x01]), (phone, [0x00, 0x01])], &radios);
        assert_eq!(local_trans, vec![(pc, [0x01, 0x01])]);
        let empty_radios = super::visible_multipoint_hosts(&[(phone, [0x00, 0x01]), (pc, [0x02, 0x07])], &[]);
        assert_eq!(empty_radios, vec![(pc, [0x02, 0x07])]);
    }

    #[test]
    fn peer_audio_hold_mode_maps_all_states() {
        // Confirmed dual-host + pull enabled + mic off + peer owns audio -> 1 (hold Windows START).
        assert_eq!(super::compute_peer_audio_hold_mode(true, true, true, true, false, true), 1);
        // Confirmed dual-host + pull enabled + mic off + PC owns audio -> 2 (off without auto-start).
        assert_eq!(super::compute_peer_audio_hold_mode(true, true, true, true, false, false), 2);
        // Disconnected, routing off, single-host, pull off, or mic on -> 0 (off + release held stream).
        assert_eq!(super::compute_peer_audio_hold_mode(false, true, true, true, false, true), 0);
        assert_eq!(super::compute_peer_audio_hold_mode(true, false, true, true, false, true), 0);
        assert_eq!(super::compute_peer_audio_hold_mode(true, true, false, true, false, true), 0);
        assert_eq!(super::compute_peer_audio_hold_mode(true, true, true, false, false, true), 0);
        assert_eq!(super::compute_peer_audio_hold_mode(true, true, true, true, true, true), 0);
    }
}
