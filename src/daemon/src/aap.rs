//! AAP protocol: outgoing commands + parsers for the packets the AirPods push.

pub const PSM_AACP: u16 = 0x1001;

pub const HANDSHAKE: [u8; 16] = [
    0x00, 0x00, 0x04, 0x00, 0x01, 0x00, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];
pub const SET_FEATURES: [u8; 14] = [
    0x04, 0x00, 0x04, 0x00, 0x4D, 0x00, 0xFF, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];
pub const REQUEST_NOTIFS: [u8; 10] =
    [0x04, 0x00, 0x04, 0x00, 0x0F, 0x00, 0xFF, 0xFF, 0xFF, 0xFF];

/// Enable the hi-res (AAC-ELD) microphone stream — the AirPods start pushing
/// 0x58 uplink audio packets. Taken from LibrePods PR #655.
pub const START_AUDIO: [u8; 19] = [
    0x04, 0x00, 0x04, 0x00, 0x58, 0x00, 0x00, 0x00, 0x09, 0x00, 0x00, 0x01, 0x82, 0x00, 0x00, 0x00,
    0x04, 0x96, 0x00,
];
/// Stop the hi-res microphone stream.
pub const STOP_AUDIO: [u8; 12] = [
    0x04, 0x00, 0x04, 0x00, 0x58, 0x00, 0x00, 0x00, 0x02, 0x00, 0x03, 0x01,
];

// ---- AirPods Pro 3 RTBuddy heart-rate (PR #702) ----
//
// Enable = the AACP 1.3 init handshake (the four CONNECT/CAPABILITIES packets,
// sent RAW via the driver like `sendPacket` on Android) then a `sensor_stream`
// frame for the heart-rate stream. The init packets carry the `04 00 04 00`
// header inline; `sensor_stream` bakes it in too, so every constant here is a
// ready-to-send driver packet.
//
// The init packets are **unrefuted rather than confirmed**: every iOS capture
// so far began with the AACP session already established, so they were never
// seen on the wire. They are kept because the Android implementation sends them
// and nothing contradicts that.

/// AACP 1.3 init, service 0 — CONNECT (raw `sendPacket`).
pub const HR_CONNECT_SERVICE_0: [u8; 16] = [
    0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];
/// AACP 1.3 init, service 0 — CAPABILITIES (raw `sendPacket`).
pub const HR_CAPABILITIES_SERVICE_0: [u8; 7] = [0x04, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00];
/// AACP 1.3 init, service 4 — CONNECT (raw `sendPacket`).
pub const HR_CONNECT_SERVICE_4: [u8; 16] = [
    0x00, 0x00, 0x04, 0x00, 0x01, 0x00, 0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];
/// AACP 1.3 init, service 4 — CAPABILITIES (raw `sendPacket`).
pub const HR_CAPABILITIES_SERVICE_4: [u8; 7] = [0x04, 0x00, 0x04, 0x00, 0x01, 0x00, 0x00];

/// HRM_STATE control command (id 0x30), value 0x01 = on — the switch that powers
/// the PPG measurement engine.
///
/// The enable step the working Android client (upstream PR #702, produces real BPM
/// on AirPods Pro 3) sends: `sendControlCommand(HRM_STATE=0x30, true)` right after the
/// AACP 1.3 session init and before the stream start. iOS reaches the engine by another
/// (hidden) path, so the iOS PacketLogger captures never showed 0x30; the Android path
/// is the reproducible one. NOTE: sending this makes our enable byte-match Android, but
/// on the A3063 test unit the AirPods still ACK service 19 and emit no data frames — so
/// it is necessary but, standalone, not sufficient here (see hr_retry_campaign).
pub const HR_ENABLE: [u8; 11] = [0x04, 0x00, 0x04, 0x00, 0x09, 0x00, 0x30, 0x01, 0x00, 0x00, 0x00];

// ---- Sensor stream control ----
//
// Streams are started and stopped with the `0x17` … `42 0B` frame family that
// `AAP Definitions.md` already documents for Head Tracking. The frame carries a
// stream id and a sampling period in microseconds; **a period of zero stops the
// stream**. Verified against four captures — see `AAP Definitions.md` →
// "Starting and Stopping Sensor Streams" for the alignment.
//
// There are **two forms** of this frame, and mixing them produces a packet that
// appears in no capture. Across 24 observed control frames the correlation is
// exact, with no exceptions:
//
//   form A — no `10 02` after the sequence, bare stream id (0x10, 0x12, 0x13)
//   form B — `10 02` after the sequence, stream id with bit 0x40 set (0x50, 0x52, 0x53)
//
// The payload length is not a constant: it is the real byte count, so it moves
// with both the form and the width of the sequence varint (0x10 for form A with a
// two-byte varint, 0x11 / 0x12 for form B).
//
// A session captured from the connection onwards uses **form A** to start heart
// rate:
//
//   t=364.35  ->  08 13 ... period 1000000     heart rate at 1 Hz
//   t=365.92  <-  first type-19 frame          (+1.57 s)
//
// Captures that begin mid-session show only form B, which is where an earlier
// revision here got 0x53 and the `10 02` field from. That revision also fixed the
// length at 17, which is only right for form B with a one-byte varint. This is
// form A, matching both the fresh-session capture and the original constant.
//
// The Windows symptom that prompted the recheck fits: raw PPG came up but heart
// rate never did, on a daemon sending form B into a freshly established session.

/// Stream id for heart rate — data type 19.
pub const STREAM_HEART_RATE: u8 = 0x54; // HEARTRATE_COMMAND — newer firmware (version3 first digit >= 8)
pub const STREAM_HEART_RATE_LEGACY: u8 = 0x13; // HEARTRATE — older firmware
/// Stream id for 6-axis device motion — data type 16 (DEVMOTION6). This was
/// mislabelled "raw PPG": the RTBuddy schema's ServiceType enum is 16=DEVMOTION6,
/// 19=HEARTRATE. It is motion, unrelated to heart rate (Android never sends it),
/// so it is NOT part of the HR enable — the ~150 frames/window we saw were motion,
/// never PPG. Kept for reference only.
pub const STREAM_DEVMOTION6: u8 = 0x10;
/// Stream id 14 — the ACTIVITY classifier (RTBuddy SensorServiceType 14; its
/// descriptor names it "activity"), NOT head tracking as this was once labelled.
/// It reports a 23-byte record at ~5 Hz whose byte 12 is the activity state
/// (3 = still, 0/1/2 while moving). Head tracking uses DEVMOTION6 (16). Kept for
/// reference; heart rate does not need it stopped.
pub const STREAM_ACTIVITY: u8 = 0x0E;

/// One-second sampling period, in microseconds — the cadence iOS uses for heart rate.
pub const PERIOD_HEART_RATE_US: u32 = 1_000_000;
/// 50 Hz sampling period, in microseconds — the cadence iOS uses for raw PPG.
pub const PERIOD_PPG_US: u32 = 20_000;

/// Build a sensor stream control frame, ready to send via the driver.
///
/// `seq` is the sequence number the phone increments per control frame. It is
/// encoded as a **two-byte varint**, which is what both the captures and the
/// original constant here used, and what makes the payload length come out at
/// 16 — so pass a value that stays inside 14 bits and just count up. Whether the
/// AirPods validate it is untested.
///
/// Pass `period_us = 0` to stop the stream.
///
/// Reproduces the captured heart-rate start frame byte-for-byte (`seq = 152`
/// there, encoding as `98 01`):
/// `04 00 04 00 17 00 00 00 10 00 10 00 08 98 01 42 0b 08 13 10 02 1a 05 01 40 42 0f 00`
pub fn sensor_stream(seq: u16, stream_id: u8, period_us: u32) -> [u8; 28] {
    // Two-byte varint: low 7 bits with the continuation bit, then the next 7.
    let s0 = 0x80 | (seq & 0x7F) as u8;
    let s1 = ((seq >> 7) & 0x7F) as u8;
    let p = period_us.to_le_bytes();
    [
        0x04, 0x00, 0x04, 0x00, // header
        0x17, 0x00, 0x00, 0x00, // opcode
        0x10, 0x00, // service
        0x10, 0x00, // payload length = 16
        0x08, s0, s1, // sequence, two-byte varint
        0x42, 0x0B, // field 8, 11 bytes
        0x08, stream_id, //   stream id
        0x10, 0x02, //   field 2 = 2
        0x1A, 0x05, //   field 3, 5 bytes
        0x01, p[0], p[1], p[2], p[3], // mode 1 + period µs, little-endian
    ]
}

/// Kavish's confirmed-working heart-rate START frame (from the LibrePods maintainer, Discord
/// 2026-08-13: "this is what finally worked for me"). On newer AirPods Pro 3 firmware
/// the HR service id MOVED: it's now **84 (0x54)**, not 19 (0x13) — and the top-level
/// message carries an extra field-2=2 vs the generic `sensor_stream`. 1 Hz (period
/// 1 000 000 µs, the last 4 bytes = UINT32 LE). `seq` is a plain request counter (its
/// value is irrelevant); keep it < 128 so it stays a single-byte varint like his.
/// The maintainer's `setSensorServiceReportInterval` frame — sets a sensor service's
/// report interval (START = 1 Hz / period 1e6 µs, STOP = period 0). `service` is
/// HEARTRATE_COMMAND (84) or HEARTRATE (19) per firmware. Matches his
/// `SensorDataWX{ ServiceSettings{ service, setting=2, config=0x01+interval_µs_LE } }`.
pub fn hr_stream(seq: u8, service: u8, period_us: u32) -> [u8; 29] {
    let p = period_us.to_le_bytes();
    [
        0x04, 0x00, 0x04, 0x00, // header
        0x17, 0x00, 0x00, 0x00, // opcode (BuddyCommand)
        0x10, 0x00, // descriptor (SensorDataWX)
        0x11, 0x00, // payload length = 17
        0x08, seq & 0x7F, // sequence, single-byte varint
        0x10, 0x02, // top-level field 2 = 2
        0x42, 0x0B, // field 8 (ServiceSettings), 11 bytes
        0x08, service, //   service (84 = HEARTRATE_COMMAND / 19 = HEARTRATE)
        0x10, 0x02, //   setting = 2
        0x1A, 0x05, //   config, 5 bytes
        0x01, p[0], p[1], p[2], p[3], // 0x01 + interval µs, little-endian
    ]
}

/// SensorDataWX `request_all_descriptors` (protobuf field 4, `22 00` = empty
/// message) on the Sensor Data WX service. A *named discovery call* from the
/// RTBuddy schema (pabloaul/apple-wireshark): iOS sends it twice at session open —
/// once without `log_type`, once with `log_type=2` — before any stream. The daemon
/// never sent these. Two-byte varint seq → length field 5 (no log_type) or 7.
pub fn request_all_descriptors(seq: u16, log_type: bool) -> Vec<u8> {
    let s0 = 0x80 | (seq & 0x7F) as u8;
    let s1 = ((seq >> 7) & 0x7F) as u8;
    let mut payload = vec![0x08, s0, s1];
    if log_type {
        payload.extend_from_slice(&[0x10, 0x02]); // log_type = 2
    }
    payload.extend_from_slice(&[0x22, 0x00]); // field 4 (request_all_descriptors), empty
    let len = (payload.len() as u16).to_le_bytes();
    let mut f = vec![
        0x04, 0x00, 0x04, 0x00, 0x17, 0x00, 0x00, 0x00, 0x10, 0x00, len[0], len[1],
    ];
    f.extend_from_slice(&payload);
    f
}

/// Parse the `0x2E` **Connected Devices** packet: the list of hosts the AirPods
/// are currently connected to. Returns each device's 48-bit address.
///
/// This is the multipoint ground truth, and the only party that has it is the
/// buds themselves — measured 2026-08-31, during a Teams call the AirPods moved
/// the audio to the phone while the Windows endpoint, the Bluetooth link and our
/// AAP channel all still reported healthy. `0x2E` announced the phone **3.2
/// seconds before** Windows noticed anything.
///
/// Layout, from two captures (one device, then two):
///
/// ```text
/// 04 00 04 00 2e 00 | 01 00 01 | 20 bd 1d 72 90 9c 02 06
/// 04 00 04 00 2e 00 | 01 22 02 | 68 44 65 83 8a 74 01 00 | 20 bd 1d 72 90 9c 02 06
///                      |  |  `- count                        `- this PC's radio
///                      |  `- flags
///                      `- constant 0x01
/// ```
///
/// Each entry is 8 bytes: a 6-byte address then 2 bytes of per-device flags
/// (this host showed `02 06`, the phone `01 00`). The flags are NOT interpreted
/// here — two samples is not enough to know what they mean, and the count plus
/// the addresses already answer the question we care about.
///
/// The address is **big-endian**, i.e. it reads in the same order as a
/// `BLUETOOTH_ADDRESS.ullLong`, so the two compare directly. (First written as
/// little-endian, which produced this machine's radio byte-reversed —
/// `9c90721dbd20` against the real `20bd1d72909c` — and so never matched.)
pub fn parse_connected_devices(data: &[u8]) -> Option<Vec<(u64, [u8; 2])>> {
    if data.len() < 9 || data[..4] != HEADER || data[4] != 0x2E {
        return None;
    }
    let count = data[8] as usize;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let base = 9 + i * 8;
        if base + 8 > data.len() {
            break;
        }
        let mut addr = 0u64;
        for b in &data[base..base + 6] {
            addr = (addr << 8) | *b as u64; // big-endian, matching BLUETOOTH_ADDRESS
        }
        out.push((addr, [data[base + 6], data[base + 7]]));
    }
    Some(out)
}

/// The two per-device flag bytes of an 0x2E entry are **not** a device class.
///
/// A first version of this guessed a device type from them, on one capture where
/// this PC was `02 06` and a phone `01 00`. More data killed it: over 23 packets
/// this same PC appeared as `02 06` (15x), `01 06` (4x) and `02 04` (4x). A value
/// that changes for a fixed device cannot be its class — it looks like connection
/// or stream state. Until we know what it means, no label is inferred from it: a
/// wrong "Computer" next to the user's iPhone is worse than an honest "Unknown".
///
/// Kept as a formatter so the bytes still reach the log, where more samples can
/// eventually settle what they are.
pub fn flags_hex(flags: [u8; 2]) -> String {
    format!("{:02x} {:02x}", flags[0], flags[1])
}

/// Audio-route diagnostics: the opcodes `AAP Definitions.md` names as carrying
/// routing/stream state, which the daemon does not yet interpret.
///
/// Why they matter (measured 2026-08-31, a Teams call): the AirPods can move the
/// audio to the phone while the AAP channel keeps flowing, the Bluetooth link
/// stays connected and the Windows endpoint still reports OK — so *every* signal
/// the daemon watches today reads healthy and it never notices. The buds are the
/// only party that knows, and if they announce it at all it is on one of these:
///
///   0x2B Stream State Info · 0x44 Send Smart Routing 2.0 Info
///   0x52 Source Context    · 0x2E Connected Devices (carries BT addresses)
///
/// Returns the opcode and a hex dump so a reproduction shows which one fires and
/// what it says. Once that is known, this becomes the reclaim trigger.
pub fn route_diag(data: &[u8]) -> Option<(u8, String)> {
    if data.len() < 6 || data[..4] != HEADER {
        return None;
    }
    let op = data[4];
    if !matches!(op, 0x2B | 0x2E | 0x44 | 0x52) {
        return None;
    }
    let dump = data
        .iter()
        .take(64)
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(" ");
    Some((op, dump))
}

/// Human-readable name for the opcodes `route_diag` reports.
pub fn route_opcode_name(op: u8) -> &'static str {
    match op {
        0x2B => "Stream State Info",
        0x2E => "Connected Devices",
        0x44 => "Smart Routing 2.0 Info",
        0x52 => "Source Context",
        _ => "?",
    }
}

/// True if `data` is a 0x58 uplink audio packet (carries AAC-ELD frames).
pub fn is_audio_packet(data: &[u8]) -> bool {
    data.len() >= 8
        && data[0] == 0x04
        && data[2] == 0x04
        && data[4] == 0x58
        && data[6] == 0x01
        && data[7] == 0x00
}

/// 0x58 packet layout (PR #655): a 22-byte header, then one or more access
/// units, each a 5-byte record header (length at byte 4) followed by the AU
/// payload. Calls `f` with each AU's AAC-ELD bytes.
pub fn for_each_au(sdu: &[u8], mut f: impl FnMut(&[u8])) {
    const HEADER_LEN: usize = 22;
    let mut off = HEADER_LEN;
    while off + 5 <= sdu.len() {
        let au_len = sdu[off + 4] as usize;
        let start = off + 5;
        let end = start + au_len;
        if au_len == 0 || end > sdu.len() {
            break;
        }
        f(&sdu[start..end]);
        off = end;
    }
}

/// Listening-mode (ANC) control command. value = mode (1 off, 2 anc, 3 transparency, 4 adaptive).
pub fn anc_command(mode: u8) -> [u8; 11] {
    control_command(0x0D, mode)
}

/// Generic AAP control command (opcode 0x09): `[HEADER, 0x09, 0x00, id, value, 0,0,0]`.
/// ANC and the boolean feature toggles are all this shape.
pub fn control_command(id: u8, value: u8) -> [u8; 11] {
    [0x04, 0x00, 0x04, 0x00, 0x09, 0x00, id, value, 0x00, 0x00, 0x00]
}

/// Boolean feature toggle: 0x01 = on, 0x02 = off (matches the AirPods encoding).
pub fn feature_command(id: u8, on: bool) -> [u8; 11] {
    control_command(id, if on { 0x01 } else { 0x02 })
}

/// If `data` is a control-command status for `id` (opcode 0x09), return its value byte.
pub fn parse_control_value(data: &[u8], id: u8) -> Option<u8> {
    if data.len() >= 8 && data[..4] == HEADER && data[4] == 0x09 && data[6] == id {
        Some(data[7])
    } else {
        None
    }
}

/// Parse a rename packet the app sends over the proxy: `[HEADER, 0x1A, 0x00,
/// 0x01, size, 0x00, ...name]`. Returns the new device name.
pub fn parse_rename(data: &[u8]) -> Option<String> {
    if data.len() >= 9 && data[..4] == HEADER && data[4] == 0x1A {
        let size = data[7] as usize;
        if data.len() >= 9 + size {
            return String::from_utf8(data[9..9 + size].to_vec()).ok();
        }
    }
    None
}

/// Build a rename command for the AirPods (the inverse of `parse_rename`):
/// `[HEADER, 0x1A, 0x00, 0x01, size, 0x00, ...name]`.
pub fn build_rename(name: &str) -> Vec<u8> {
    let bytes = name.as_bytes();
    let mut f = vec![0x04, 0x00, 0x04, 0x00, 0x1A, 0x00, 0x01, bytes.len() as u8, 0x00];
    f.extend_from_slice(bytes);
    f
}

/// Conversational Awareness event (opcode 0x4B): the AirPods signal that you
/// started/stopped speaking; the status byte drives the host-side volume duck.
/// 1 = start, 2 = reduce, 3 = partial, 4/6/7 = end.
pub fn parse_conversational_awareness(data: &[u8]) -> Option<u8> {
    if data.len() >= 10 && data[..4] == HEADER && data[4] == 0x4B {
        Some(data[9])
    } else {
        None
    }
}

pub fn anc_name(mode: u8) -> &'static str {
    match mode {
        1 => "Off",
        2 => "Noise Cancellation",
        3 => "Transparency",
        4 => "Adaptive",
        _ => "?",
    }
}

#[derive(Default, Clone, Copy)]
pub struct Battery {
    pub headphone: Option<u8>,
    pub left: Option<u8>,
    pub right: Option<u8>,
    pub case: Option<u8>,
    /// Distinguish an absent case from an update for the earbuds alone.
    pub case_reported: bool,
    // Per-component charging flag (status byte 0x01 charging, 0x05 charging in case).
    pub headphone_charging: bool,
    pub left_charging: bool,
    pub right_charging: bool,
    pub case_charging: bool,
}

const HEADER: [u8; 4] = [0x04, 0x00, 0x04, 0x00];

/// If `data` is a battery packet (opcode 0x04), return the parsed levels.
pub fn parse_battery(data: &[u8]) -> Option<Battery> {
    if data.len() < 7 || data[..4] != HEADER || data[4] != 0x04 {
        return None;
    }
    let payload = &data[4..]; // starts at opcode
    let count = payload[2] as usize;
    let mut b = Battery::default();
    for i in 0..count {
        let base = 3 + i * 5;
        if base + 3 >= payload.len() {
            break;
        }
        // status 0x04 = component not connected/present; level 0xFF (255) = the
        // slot exists but is absent (e.g. the headphone slot on earbuds) -> both
        // report as unknown. (0x05 = charging in case, level valid.)
        let status = payload[base + 3];
        let raw = payload[base + 2];
        let level = if status == 0x04 || raw > 100 {
            None
        } else {
            Some(raw)
        };
        // 0x01 = charging, 0x05 = charging while in the case; both mean "charging".
        let charging = status == 0x01 || status == 0x05;
        match payload[base] {
            0x01 => {
                b.headphone = level;
                b.headphone_charging = charging;
            }
            0x02 => {
                b.right = level;
                b.right_charging = charging;
            }
            0x04 => {
                b.left = level;
                b.left_charging = charging;
            }
            0x08 => {
                b.case_reported = true;
                b.case = level;
                b.case_charging = charging && level.is_some();
            }
            _ => {}
        }
    }
    Some(b)
}

/// In-ear state of one earbud, as reported by the AAP ear-detection packet.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EarStatus {
    InEar,
    OutOfEar,
    InCase,
    Disconnected,
    /// 0x04 — a transitional value the iOS capture found: emitted only while a bud
    /// is *in motion* between resting states, never at rest. Callers should hold
    /// the previous state rather than act on it, to avoid false auto-pauses.
    Transitional,
    /// Unrecognized status byte — never treat as a confirmed removal (`OutOfEar`);
    /// hold the previous reliable verdict just like `Transitional` (Issue 05).
    Unknown,
}

impl EarStatus {
    fn from_byte(b: u8) -> EarStatus {
        match b {
            0x00 => EarStatus::InEar,
            0x01 => EarStatus::OutOfEar,
            0x02 => EarStatus::InCase,
            0x03 => EarStatus::Disconnected,
            0x04 => EarStatus::Transitional,
            _ => EarStatus::Unknown,
        }
    }
    pub fn in_ear(self) -> bool {
        self == EarStatus::InEar
    }
    /// True for `Transitional` (0x04) or `Unknown` — callers should keep the prior state.
    pub fn is_transitional(self) -> bool {
        matches!(self, EarStatus::Transitional | EarStatus::Unknown)
    }
}

/// If `data` is an ear-detection packet (opcode 0x06), return the (primary,
/// secondary) earbud statuses. Which physical bud is "primary" varies, so
/// callers should treat them symmetrically (e.g. "is any bud in ear").
pub fn parse_ear_detection(data: &[u8]) -> Option<(EarStatus, EarStatus)> {
    if data.len() >= 8 && data[..4] == HEADER && data[4] == 0x06 {
        Some((EarStatus::from_byte(data[6]), EarStatus::from_byte(data[7])))
    } else {
        None
    }
}

/// Device metadata (from the iOS capture) parsed from the 0x1D packet: model
/// number, firmware version and serial. The payload is a short header then a run
/// of NUL-terminated UTF-8 strings in a stable order:
/// `[name, model, manufacturer, serial, firmware, …]` (see `AAP Definitions.md`
/// → "0x1D — device identity"). The strings start at offset 11 (bytes 5..11 are
/// an undecoded header); see `refs/wpods/src/WPods/Core/Aap.cs` `ApplyDeviceInfo`.
/// Best-effort — returns None if it can't be read.
///
/// NOTE: fields must be taken by POSITION, never filtered. A previous version
/// filtered out non-ASCII strings, which dropped a Chinese/Japanese device name
/// (`そらのAirPods Pro`) and shifted every following field by one — so the model
/// came out as the manufacturer (`Apple Inc.`). Do not re-introduce filtering.
pub fn parse_metadata(data: &[u8]) -> Option<(String, String, String)> {
    if data.len() < 12 || data[..4] != HEADER || data[4] != 0x1D {
        return None;
    }
    // Walk NUL-terminated UTF-8 strings from offset 11, in order.
    let mut rest: &[u8] = &data[11..];
    let mut next = || -> String {
        let end = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
        let s = String::from_utf8_lossy(&rest[..end]).trim().to_string();
        rest = if end < rest.len() {
            &rest[end + 1..]
        } else {
            &[]
        };
        s
    };
    let _name = next(); // fields[0] = Bluetooth advertising name (may be non-ASCII)
    let model = next(); // fields[1] = model number, e.g. A2084
    let _manufacturer = next(); // fields[2] = manufacturer
    let serial = next(); // fields[3] = serial number
    let firmware = next(); // fields[4] = firmware version
    if model.is_empty() && firmware.is_empty() {
        return None;
    }
    Some((model, firmware, serial))
}

/// If `data` reports the listening mode (control command 0x09, id 0x0D),
/// return the mode value.
pub fn parse_anc_mode(data: &[u8]) -> Option<u8> {
    if data.len() >= 8 && data[..4] == HEADER && data[4] == 0x09 && data[6] == 0x0D {
        Some(data[7])
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(op: u8) -> Vec<u8> {
        vec![0x04, 0x00, 0x04, 0x00, op]
    }

    #[test]
    fn battery_parses_levels_and_charging() {
        // right = 80% charging (status 0x01), left = 100% not charging (0x00).
        let data = vec![
            0x04, 0x00, 0x04, 0x00, // header
            0x04, 0x00, 0x02, // opcode 0x04, _, count = 2
            0x02, 0x00, 0x50, 0x01, 0x00, // right 80%, charging
            0x04, 0x00, 0x64, 0x00, 0x00, // left 100%, not charging
        ];
        let b = parse_battery(&data).expect("battery packet");
        assert_eq!(b.right, Some(80));
        assert!(b.right_charging);
        assert_eq!(b.left, Some(100));
        assert!(!b.left_charging);
        // Not a battery packet if the opcode differs.
        let mut other = data.clone();
        other[4] = 0x09;
        assert!(parse_battery(&other).is_none());
    }

    #[test]
    fn anc_mode_parses_0x09_0x0d() {
        let data = [0x04, 0x00, 0x04, 0x00, 0x09, 0x00, 0x0D, 0x02];
        assert_eq!(parse_anc_mode(&data), Some(2));
        // Wrong control id → None.
        let data2 = [0x04, 0x00, 0x04, 0x00, 0x09, 0x00, 0x28, 0x01];
        assert_eq!(parse_anc_mode(&data2), None);
    }

    #[test]
    fn control_value_parses_feature_toggle() {
        let data = [0x04, 0x00, 0x04, 0x00, 0x09, 0x00, 0x28, 0x01];
        assert_eq!(parse_control_value(&data, 0x28), Some(0x01));
        assert_eq!(parse_control_value(&data, 0x34), None);
    }

    #[test]
    fn ear_detection_parses_both_buds() {
        let data = [0x04, 0x00, 0x04, 0x00, 0x06, 0x00, 0x00, 0x01];
        let (a, b) = parse_ear_detection(&data).expect("ear packet");
        assert_eq!(a, EarStatus::InEar);
        assert_eq!(b, EarStatus::OutOfEar);
        assert!(a.in_ear());
        assert!(!b.in_ear());
        // Issue 05: unknown status bytes must decode as Unknown (inconclusive), not OutOfEar.
        let unk = [0x04, 0x00, 0x04, 0x00, 0x06, 0x00, 0x05, 0xFF];
        let (u1, u2) = parse_ear_detection(&unk).expect("unknown ear packet");
        assert_eq!(u1, EarStatus::Unknown);
        assert_eq!(u2, EarStatus::Unknown);
        assert!(u1.is_transitional());
        assert!(!u1.in_ear());
    }

    #[test]
    fn connected_devices_parses_big_endian_addr() {
        let data = vec![
            0x04, 0x00, 0x04, 0x00, 0x2E, // header + opcode
            0x00, 0x01, 0x00, 0x01, // _ , const 0x01, _, count = 1
            0x20, 0xbd, 0x1d, 0x72, 0x90, 0x9c, // address (big-endian)
            0x02, 0x06, // flags
        ];
        let devs = parse_connected_devices(&data).expect("0x2e packet");
        assert_eq!(devs, vec![(0x20bd_1d72_909c, [0x02, 0x06])]);
    }

    #[test]
    fn anc_command_matches_generic_control() {
        assert_eq!(anc_command(2), control_command(0x0D, 2));
        assert_eq!(
            anc_command(2),
            [0x04, 0x00, 0x04, 0x00, 0x09, 0x00, 0x0D, 0x02, 0x00, 0x00, 0x00]
        );
        assert_eq!(feature_command(0x28, true)[7], 0x01);
        assert_eq!(feature_command(0x28, false)[7], 0x02);
    }

    #[test]
    fn rename_round_trips() {
        let pkt = build_rename("Pods");
        assert_eq!(parse_rename(&pkt), Some("Pods".to_string()));
        assert_eq!(&pkt[..6], &[0x04, 0x00, 0x04, 0x00, 0x1A, 0x00]);
        assert_eq!(pkt[7], 4); // name length
    }

    #[test]
    fn metadata_parses_japanese_and_chinese_names_in_order() {
        // 0x1D packet: header + opcode + 6 undecoded bytes (5..11) + UTF-8 strings.
        let build = |name: &str| -> Vec<u8> {
            let mut d = vec![0x04, 0x00, 0x04, 0x00, 0x1D];
            d.extend_from_slice(&[0x00, 0x02, 0xD5, 0x00, 0x04, 0x00]); // bytes 5..11
            d.extend_from_slice(name.as_bytes());
            d.push(0);
            d.extend_from_slice(b"A2084");
            d.push(0);
            d.extend_from_slice(b"Apple Inc.");
            d.push(0);
            d.extend_from_slice(b"SN1234567890");
            d.push(0);
            d.extend_from_slice(b"5B58");
            d.push(0);
            d
        };
        // Japanese name (the regression: filtering non-ASCII shifted model to "Apple Inc.").
        let (model, firmware, serial) = parse_metadata(&build("そらのAirPods Pro")).expect("metadata");
        assert_eq!(model, "A2084");
        assert_eq!(firmware, "5B58");
        assert_eq!(serial, "SN1234567890");
        // Chinese name must behave identically.
        let (model, firmware, serial) = parse_metadata(&build("我的AirPods Pro")).expect("metadata");
        assert_eq!(model, "A2084");
        assert_eq!(firmware, "5B58");
        assert_eq!(serial, "SN1234567890");
        // Not a 0x1D packet → None.
        assert!(parse_metadata(&[0x04, 0x00, 0x04, 0x00, 0x09, 0x00]).is_none());
    }

    #[test]
    fn metadata_tolerates_truncated_tail() {
        // Only name + model present: model must still parse; later fields are "".
        let mut d = vec![0x04, 0x00, 0x04, 0x00, 0x1D];
        d.extend_from_slice(&[0x00, 0x02, 0xD5, 0x00, 0x04, 0x00]);
        d.extend_from_slice(b"Pods");
        d.push(0);
        d.extend_from_slice(b"A2032");
        d.push(0);
        let (model, firmware, serial) = parse_metadata(&d).expect("metadata");
        assert_eq!(model, "A2032");
        assert_eq!(firmware, "");
        assert_eq!(serial, "");
    }

    #[test]
    fn audio_packet_detection() {
        let good = [0x04, 0x00, 0x04, 0x00, 0x58, 0x00, 0x01, 0x00, 0, 0];
        assert!(is_audio_packet(&good));
        let bad = [0x04, 0x00, 0x04, 0x00, 0x58, 0x00, 0x00, 0x00];
        assert!(!is_audio_packet(&bad));
        assert!(!is_audio_packet(&good[..6]));
    }

    #[test]
    fn sensor_stream_has_expected_shape() {
        let f = sensor_stream(152, STREAM_HEART_RATE, PERIOD_HEART_RATE_US);
        assert_eq!(f.len(), 28);
        assert_eq!(&f[..4], &[0x04, 0x00, 0x04, 0x00]);
        assert_eq!(&f[12..14], &[0x08, 0x80 | (152 & 0x7F)]);
        let h = hr_stream(5, STREAM_HEART_RATE, PERIOD_HEART_RATE_US);
        assert_eq!(h.len(), 29);
        assert_eq!(&h[12..14], &[0x08, 5]);
    }

    #[test]
    fn for_each_au_walks_access_units() {
        // header (22) + two 5-byte record headers with payloads of 3 and 2 bytes.
        let mut sdu = vec![0u8; 22];
        sdu.extend_from_slice(&[0, 0, 0, 0, 3, 0xAA, 0xBB, 0xCC]);
        sdu.extend_from_slice(&[0, 0, 0, 0, 2, 0xDD, 0xEE]);
        let mut aus = Vec::new();
        for_each_au(&sdu, |au| aus.push(au.to_vec()));
        assert_eq!(aus, vec![vec![0xAA, 0xBB, 0xCC], vec![0xDD, 0xEE]]);
    }
}

