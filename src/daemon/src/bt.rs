//! Locate the paired AirPods and return their 48-bit Bluetooth address.

use std::mem::{size_of, zeroed};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use windows_sys::Win32::Devices::Bluetooth::{
    BLUETOOTH_DEVICE_INFO, BLUETOOTH_DEVICE_SEARCH_PARAMS, BLUETOOTH_FIND_RADIO_PARAMS,
    BLUETOOTH_RADIO_INFO, BluetoothFindDeviceClose, BluetoothFindFirstDevice,
    BluetoothFindFirstRadio, BluetoothFindNextDevice, BluetoothFindNextRadio, BluetoothFindRadioClose,
    BluetoothGetRadioInfo, BluetoothSetServiceState,
};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::core::GUID;

// Core Audio + Kernel-Streaming one-shot COM surface. This is the piece that
// actually makes Windows connect/disconnect the headset: BluetoothSetServiceState
// only flips the service *registration*, so when A2DP is already enabled it
// returns Win32 87 and never opens the link. The KSPROPERTY_ONESHOT_* call on the
// BTHENUM filter is what the OS Settings toggle does. We use the `windows` crate
// here (vtable helpers) — the plain windows-sys GUIDs above stay for the classic
// Bluetooth API.
use windows::core::{GUID as WinGuid, PCWSTR};
use windows::Win32::Media::Audio::{
    eAll, IDeviceTopology, IMMDeviceEnumerator, MMDeviceEnumerator, DEVICE_STATE,
    DEVICE_STATE_ACTIVE, DEVICE_STATE_UNPLUGGED,
};
use windows::Win32::Media::KernelStreaming::{
    IKsControl, KSIDENTIFIER, KSPROPERTY_ONESHOT_DISCONNECT, KSPROPERTY_ONESHOT_RECONNECT,
    KSPROPERTY_TYPE_GET, KSPROPSETID_BtAudio,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED, STGM_READ,
};
use windows::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY;

// Classic-audio service GUIDs — A2DP AudioSink + Handsfree.
const AUDIO_SINK: GUID = GUID {
    data1: 0x0000_110b, data2: 0, data3: 0x1000,
    data4: [0x80, 0x00, 0x00, 0x80, 0x5f, 0x9b, 0x34, 0xfb],
};
const HANDSFREE: GUID = GUID {
    data1: 0x0000_111e, data2: 0, data3: 0x1000,
    data4: [0x80, 0x00, 0x00, 0x80, 0x5f, 0x9b, 0x34, 0xfb],
};

// ---- Stereo-Lock -----------------------------------------------------------
//
// Windows will happily put the AirPods on the Hands-Free (HFP, 0x111E) profile
// the instant an app opens the microphone — which collapses playback to mono
// "telephone" quality mid-game / mid-call. Stereo-Lock keeps the buds on the
// stereo A2DP (AudioSink, 0x110B) profile instead: `set_audio_connected(mac,
// true)` then ENABLES AudioSink and explicitly DISABLES Hands-Free. Turning the
// lock off restores the old behaviour (both profiles enabled, HFP available).
//
// Persisted by the daemon to %LOCALAPPDATA%\Sorapods\config.json (default true),
// and toggled through `Command::SetStereoLock`.
static STEREO_LOCK: AtomicBool = AtomicBool::new(true);

/// Force the stereo (A2DP-only) audio profile. Called at startup from the
/// persisted config and whenever the user toggles `Command::SetStereoLock`.
pub fn set_stereo_lock(enabled: bool) {
    STEREO_LOCK.store(enabled, Ordering::SeqCst);
}

/// Current Stereo-Lock setting (default `true`).
pub fn stereo_lock() -> bool {
    STEREO_LOCK.load(Ordering::SeqCst)
}

/// Real Bluetooth connect/disconnect of the AirPods' AUDIO.
///
/// `BluetoothSetServiceState` only toggles the audio service *registration*: when
/// A2DP is already enabled it returns Win32 87 and does not open the link, which is
/// why every "connect"/"repair" appeared to do nothing. The actual link is opened
/// by sending `KSPROPERTY_ONESHOT_RECONNECT` / `KSPROPERTY_ONESHOT_DISCONNECT` to the
/// device's BTHENUM / BTHHFENUM KS filter (what the Windows Settings toggle does).
///
/// * `connect = true`  — first sync the service state (A2DP on; HFP per Stereo-Lock,
///   treating 87/1168 as "already in that state"), then fire the KS one-shot
///   reconnect to really bring the link up. When the service sync just (re)enabled
///   A2DP (`last_service_codes().0 == 0`), PnP may not have published the render
///   endpoint yet, so a failed first one-shot is retried once after 600 ms.
///   Returns true if the one-shot fired.
/// * `connect = false` — fire the KS one-shot disconnect and nothing else. The
///   destructive `BluetoothSetServiceState(..., AUDIO_SINK, DISABLE)` fallback is
///   GONE: unregistering the A2DP service made the endpoint vanish (and left the
///   ACL up), which is what wedged disconnects on Intel SST offloaded endpoints.
pub fn set_audio_connected(mac: u64, connect: bool) -> bool {
    if connect {
        // 1) Registration sync: tell Windows A2DP should be enabled (and HFP off
        //    under Stereo-Lock). 87/1168 mean "already in that state" — benign.
        let svc_any = sync_audio_services(mac, true);
        // Did the sync just (re)enable A2DP? Its code lands in slot 0 of the pair.
        let a2dp_code = last_service_codes().0;
        // 2) The real connect: KSPROPERTY_ONESHOT_RECONNECT on the KS filter.
        let first = ks_oneshot_audio(mac, true, false);
        let result = match first {
            Ok(n) => Ok(n),
            Err(e) if a2dp_code == 0 => {
                // A2DP was just enabled this call, so PnP may not have published
                // the render endpoint yet — the "no filter found" is a race, not a
                // failure. Give it 600 ms and retry exactly once.
                thread::sleep(Duration::from_millis(600));
                ks_oneshot_audio(mac, true, false)
                    .map_err(|e2| format!("{e}; retry after 600ms: {e2}"))
            }
            Err(e) => Err(e),
        };
        match result {
            Ok(n) => {
                set_ks_status(&format!(
                    "ks_oneshot reconnect ok: {n} filter(s) accepted (service-sync any={svc_any})"
                ));
                true
            }
            Err(e) => {
                set_ks_status(&format!(
                    "ks_oneshot reconnect failed: {e} (service-sync any={svc_any})"
                ));
                svc_any
            }
        }
    } else {
        // Cleanly drop the BT audio link via the KS one-shot disconnect; this does
        // NOT unregister A2DP, so a later connect is instant. There is deliberately
        // NO fallback to `sync_audio_services(mac, false)` — doing that calls
        // BluetoothSetServiceState(..., AUDIO_SINK, DISABLE), which unregisters the
        // A2dp service, makes the endpoint disappear, and still leaves the ACL up.
        match ks_oneshot_audio(mac, false, false) {
            Ok(n) => {
                set_ks_status(&format!("ks_oneshot disconnect ok: {n} filter(s) accepted"));
                true
            }
            Err(e) => {
                set_ks_status(&format!("ks_oneshot disconnect failed: {e}"));
                false
            }
        }
    }
}

/// Sync the classic Bluetooth audio *service registration* (A2DP / HFP). This is
/// the old `set_audio_connected` body: walk every radio (a machine can have more
/// than one adapter and the buds may be paired through a non-first one) and toggle
/// the AudioSink / Handsfree service state. Win32 87 (ERROR_INVALID_PARAMETER) and
/// 1168 (ERROR_NOT_FOUND) are treated as "already in that state", i.e. benign.
fn sync_audio_services(mac: u64, connect: bool) -> bool {
    unsafe {
        let dev = match device_info(mac) {
            Some(d) => d,
            None => return false,
        };
        let flags: u32 = if connect { 1 } else { 0 }; // ENABLE / DISABLE
        // Stereo-Lock: on connect with the lock ON, ENABLE AudioSink (A2DP) and
        // force Hands-Free OFF so Windows cannot fall back to mono telephone
        // quality. Lock OFF: enable both. Disconnect: both off.
        let handsfree_flags: u32 = if connect && stereo_lock() { 0 } else { flags };
        // Try EVERY radio, not just the first: a machine can have a disabled
        // adapter alongside the live one, and BluetoothFindFirstRadio hands back
        // whichever enumerates first — not necessarily the one the buds use.
        let mut rparams: BLUETOOTH_FIND_RADIO_PARAMS = zeroed();
        rparams.dwSize = size_of::<BLUETOOTH_FIND_RADIO_PARAMS>() as u32;
        let mut hradio: HANDLE = std::ptr::null_mut();
        let hfind = BluetoothFindFirstRadio(&rparams, &mut hradio);
        if hfind.is_null() {
            return false;
        }
        let (mut best_a, mut best_b) = (u32::MAX, u32::MAX);
        let mut any = false;
        loop {
            let a = BluetoothSetServiceState(hradio, &dev, &AUDIO_SINK, flags);
            let b = BluetoothSetServiceState(hradio, &dev, &HANDSFREE, handsfree_flags);
            CloseHandle(hradio);
            if a < best_a { best_a = a; }
            if b < best_b { best_b = b; }
            any |= service_ok(a) || service_ok(b);
            hradio = std::ptr::null_mut();
            if BluetoothFindNextRadio(hfind, &mut hradio) == 0 {
                break;
            }
        }
        BluetoothFindRadioClose(hfind);
        LAST_SERVICE_CODES.store(((best_a as u64) << 32) | best_b as u64, Ordering::Relaxed);
        any
    }
}

/// "The service is already in the requested state" — 0 (success), 87 (invalid
/// parameter when A2DP is already enabled) and 1168 (not found when already off /
/// absent) are all normal, not failures.
fn service_ok(code: u32) -> bool {
    code == 0 || code == 87 || code == 1168
}

/// Win32 result of the last `set_audio_connected` call, as (AudioSink, Handsfree).
///
/// The bool that `set_audio_connected` returns collapses two Win32 codes into
/// "something worked", which left the reclaim campaign logging `= false` with no
/// way to tell a device that is merely busy mid-handoff (retry!) from one that is
/// gone (give up) or an access-denied (needs elevation). Read this right after a
/// call to log what actually happened. 0 = ERROR_SUCCESS.
static LAST_SERVICE_CODES: AtomicU64 = AtomicU64::new(0);

pub fn last_service_codes() -> (u32, u32) {
    let v = LAST_SERVICE_CODES.load(Ordering::Relaxed);
    ((v >> 32) as u32, v as u32)
}

// ---- KS one-shot connect/disconnect ----------------------------------------
//
// Port of refs/wpods/native/helper/wpods_native.cpp `send_oneshot` /
// `find_bt_audio_filters` / `find_container_id`. Pure Rust: cfgmgr32 finds the
// BTHENUM devnode's ContainerId, Core Audio enumerates the audio endpoints with
// that ContainerId, and each endpoint's connected KS filter (BTHENUM = A2DP,
// BTHHFENUM = HFP) is sent KSPROPERTY_ONESHOT_RECONNECT/DISCONNECT.
//
// `KSPROPERTY_ONESHOT_RECONNECT` = 0 and `KSPROPERTY_ONESHOT_DISCONNECT` = 1 in
// ksmedia.h's `KSPROPERTY_BTAUDIO` enum (the `windows` crate exports them as
// `KSPROPERTY_BTAUDIO` newtypes; we read `.0`).

/// VARIANT type of a `VT_CLSID` PROPVARIANT (the container id is a GUID).
const VT_CLSID: u16 = 72;

/// `DEVPKEY_Device_ContainerId` — {8C7ED206-3F8A-4827-B3AB-AE9E1FAEFC6C}, pid 2.
#[repr(C)]
struct DevPropKey {
    fmtid: WinGuid,
    pid: u32,
}
const DEVPKEY_DEVICE_CONTAINERID: DevPropKey = DevPropKey {
    fmtid: WinGuid::from_u128(0x8c7ed206_3f8a_4827_b3ab_ae9e1faefc6c),
    pid: 2,
};

/// `PKEY_Device_ContainerId` — same GUID/pid, the Core Audio property-store key.
const PKEY_DEVICE_CONTAINERID: PROPERTYKEY = PROPERTYKEY {
    fmtid: WinGuid::from_u128(0x8c7ed206_3f8a_4827_b3ab_ae9e1faefc6c),
    pid: 2,
};

const CR_SUCCESS: u32 = 0;
const CM_GETIDLIST_FILTER_ENUMERATOR: u32 = 0x0000_0001;
const CM_GETIDLIST_FILTER_PRESENT: u32 = 0x0000_0100;
const CM_LOCATE_DEVNODE_NORMAL: u32 = 0;
const DEVPROP_TYPE_GUID: u32 = 0x0000_000D;

#[link(name = "cfgmgr32")]
extern "system" {
    fn CM_Get_Device_ID_List_SizeW(len: *mut u32, filter: *const u16, flags: u32) -> u32;
    fn CM_Get_Device_ID_ListW(filter: *const u16, buffer: *mut u16, bufferlen: u32, flags: u32) -> u32;
    fn CM_Locate_DevNodeW(devinst: *mut u32, deviceid: *const u16, flags: u32) -> u32;
    fn CM_Get_DevNode_PropertyW(
        devinst: u32,
        key: *const DevPropKey,
        ptype: *mut u32,
        buffer: *mut u8,
        buflen: *mut u32,
        flags: u32,
    ) -> u32;
}

/// Human-readable result of the last KS one-shot (how many filters matched, or
/// why it failed), for the daemon log.
static LAST_KS_STATUS: Mutex<Option<String>> = Mutex::new(None);

fn set_ks_status(s: &str) {
    if let Ok(mut slot) = LAST_KS_STATUS.lock() {
        *slot = Some(s.to_string());
    }
}

/// Result of the last `ks_oneshot_audio` call, for logging next to the Win32 codes.
pub fn last_ks_summary() -> String {
    match LAST_KS_STATUS.lock() {
        Ok(slot) => (*slot).clone().unwrap_or_default(),
        Err(_) => String::new(),
    }
}

/// Trigger a real Bluetooth audio connect/disconnect through the KS one-shot.
///
/// Returns `Ok(filters_issued)` on success (number of KS filters that accepted the
/// property), or `Err(reason)` if no matching filter was found or every call failed.
/// `handsfree_only` restricts the action to the HFP (BTHHFENUM) filters.
pub fn ks_oneshot_audio(mac: u64, reconnect: bool, handsfree_only: bool) -> Result<usize, String> {
    // The audio endpoints / topology are COM objects; make sure this thread has an
    // MTA. (RPC_E_CHANGED_MODE just means someone already joined an STA — ignore.)
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
            .map_err(|e| format!("IMMDeviceEnumerator CoCreateInstance failed: {e}"))?;
    let filters = find_bt_audio_filters(&enumerator, mac, handsfree_only)?;
    if filters.is_empty() {
        return Err(
            "no Bluetooth audio KS filter found (device audio endpoints / BTHENUM devnode not present)"
                .to_string(),
        );
    }
    let mut issued = 0usize;
    let mut last_err = String::new();
    for filter in &filters {
        match send_oneshot(&enumerator, filter, reconnect) {
            Ok(()) => issued += 1,
            Err(e) => last_err = format!("{e}"),
        }
    }
    if issued > 0 {
        Ok(issued)
    } else {
        Err(format!(
            "{} filter(s) found but KsProperty failed: {last_err}",
            filters.len()
        ))
    }
}

/// Look up the ContainerId GUID shared by the device's audio endpoints, via the
/// present `BTHENUM\DEV_<MAC>\` devnode in cfgmgr32.
pub(crate) fn find_container_id(mac: u64) -> Option<WinGuid> {
    let prefix: Vec<u16> = format!("BTHENUM\\DEV_{mac:012X}\\").encode_utf16().collect();
    let filter: Vec<u16> = "BTHENUM".encode_utf16().chain(std::iter::once(0)).collect();
    let flags = CM_GETIDLIST_FILTER_ENUMERATOR | CM_GETIDLIST_FILTER_PRESENT;
    unsafe {
        let mut size = 0u32;
        if CM_Get_Device_ID_List_SizeW(&mut size, filter.as_ptr(), flags) != CR_SUCCESS || size == 0 {
            return None;
        }
        let mut buf = vec![0u16; size as usize];
        let mut tries = 0;
        loop {
            let cr = CM_Get_Device_ID_ListW(filter.as_ptr(), buf.as_mut_ptr(), buf.len() as u32, flags);
            if cr == CR_SUCCESS {
                break;
            }
            // CR_BUFFER_SMALL (26): the list grew between the size query and the
            // read — grow and retry a few times.
            if cr == 26 && tries < 4 {
                tries += 1;
                let mut grown = 0u32;
                if CM_Get_Device_ID_List_SizeW(&mut grown, filter.as_ptr(), flags) != CR_SUCCESS
                    || grown == 0
                {
                    return None;
                }
                buf.resize(grown as usize, 0);
                continue;
            }
            return None;
        }
        // Multi-string walk: each entry is NUL-terminated, list ends at an empty one.
        let mut i = 0usize;
        while i < buf.len() {
            let start = i;
            while i < buf.len() && buf[i] != 0 {
                i += 1;
            }
            if i == start {
                break;
            }
            let id = &buf[start..i];
            i += 1;
            if !wide_starts_with_ci(id, &prefix) {
                continue;
            }
            let id_nul: Vec<u16> = id.iter().copied().chain(std::iter::once(0)).collect();
            let mut devinst = 0u32;
            if CM_Locate_DevNodeW(&mut devinst, id_nul.as_ptr(), CM_LOCATE_DEVNODE_NORMAL) != CR_SUCCESS
            {
                continue;
            }
            let mut guid = WinGuid::zeroed();
            let mut ptype = 0u32;
            let mut plen = size_of::<WinGuid>() as u32;
            let cr = CM_Get_DevNode_PropertyW(
                devinst,
                &DEVPKEY_DEVICE_CONTAINERID,
                &mut ptype,
                &mut guid as *mut WinGuid as *mut u8,
                &mut plen,
                0,
            );
            if cr == CR_SUCCESS && ptype == DEVPROP_TYPE_GUID && plen as usize >= size_of::<WinGuid>() {
                return Some(guid);
            }
        }
    }
    None
}

/// Case-insensitive (ASCII) prefix test on UTF-16, mirroring `_wcsnicmp`.
fn wide_starts_with_ci(hay: &[u16], needle: &[u16]) -> bool {
    hay.len() >= needle.len()
        && hay[..needle.len()]
            .iter()
            .zip(needle.iter())
            .all(|(&a, &b)| lower_u16(a) == lower_u16(b))
}

fn lower_u16(c: u16) -> u16 {
    if (b'A' as u16..=b'Z' as u16).contains(&c) { c + 32 } else { c }
}

/// True if a lower-cased KS filter path is the Hands-Free (HFP) filter — the
/// `BTHHFENUM` devnode.
fn is_bt_hfp_filter(filter_lower: &str) -> bool {
    filter_lower.contains("\\\\?\\bthhfenum")
}

/// True if a lower-cased KS filter path is an A2DP (stereo) audio filter.
///
/// Two shapes both count:
/// * the classic `\\?\bthenum#...` endpoint, and
/// * the Intel SST Bluetooth-Audio-Offload render filter, which Windows+SST swaps
///   in for an ACTIVE A2DP endpoint under the same ContainerId while it marks the
///   BTHENUM endpoint NOTPRESENT:
///   `{2}.\\?\intelaudio#ctlr_dev_...&linktype_03&...&intcbtwaverender_...`.
///   Only the `linktype_03` / `intcbt` variants are BT audio — a plain onboard
///   `\\?\intelaudio#func_01&ven_10ec...` (Realtek) must NOT match.
fn is_bt_a2dp_filter(filter_lower: &str) -> bool {
    filter_lower.contains("\\\\?\\bthenum")
        || (filter_lower.contains("\\\\?\\intelaudio")
            && (filter_lower.contains("linktype_03") || filter_lower.contains("intcbt")))
}

/// Compare the Core Audio endpoint with the paired Bluetooth device,
/// including the Intel SST offload endpoint, without relying on names.
pub(crate) fn endpoint_container(endpoint: &windows::Win32::Media::Audio::IMMDevice) -> Option<WinGuid> {
    unsafe {
        let store = endpoint.OpenPropertyStore(STGM_READ).ok()?;
        let pv = store.GetValue(&PKEY_DEVICE_CONTAINERID).ok()?;
        let value = &pv.as_raw().Anonymous.Anonymous;
        if value.vt != VT_CLSID { return None; }
        let g = value.Anonymous.puuid.as_ref()?;
        Some(WinGuid::from_values(g.data1, g.data2, g.data3, g.data4))
    }
}

/// KS filter IDs (BTHENUM = A2DP, BTHHFENUM = Hands-Free) attached to the device's
/// audio endpoints. Under Stereo-Lock the HFP filters are excluded unless
/// `handsfree_only`, so we never pull the buds onto the mono telephone profile.
///
/// Returns `Err` (with the raw filter paths that WERE seen, for the log) when an
/// endpoint with the device's ContainerId exists but none of its filters is a
/// usable BT audio filter — so a "no filter found" is diagnosable instead of a
/// bare empty list.
fn find_bt_audio_filters(
    enumerator: &IMMDeviceEnumerator,
    mac: u64,
    handsfree_only: bool,
) -> Result<Vec<String>, String> {
    let Some(container) = find_container_id(mac) else {
        return Ok(Vec::new());
    };
    let state = DEVICE_STATE(DEVICE_STATE_ACTIVE.0 | DEVICE_STATE_UNPLUGGED.0);
    let collection = match unsafe { enumerator.EnumAudioEndpoints(eAll, state) } {
        Ok(c) => c,
        Err(_) => return Ok(Vec::new()),
    };
    let count = unsafe { collection.GetCount().unwrap_or(0) };
    let lock = stereo_lock();
    let mut filters: Vec<String> = Vec::new();
    let mut raw_seen: Vec<String> = Vec::new();
    let mut container_matched = false;
    for i in 0..count {
        let Ok(endpoint) = (unsafe { collection.Item(i) }) else {
            continue;
        };
        if endpoint_container(&endpoint) != Some(container) {
            continue;
        }
        container_matched = true;
        let topology: IDeviceTopology = match unsafe { endpoint.Activate(CLSCTX_ALL, None) } {
            Ok(t) => t,
            Err(_) => continue,
        };
        let Ok(connector) = (unsafe { topology.GetConnector(0) }) else {
            continue;
        };
        let Ok(filter_pw) = (unsafe { connector.GetDeviceIdConnectedTo() }) else {
            continue;
        };
        let filter = unsafe { filter_pw.to_string().unwrap_or_default() };
        unsafe { CoTaskMemFree(Some(filter_pw.as_ptr() as *const core::ffi::c_void)) };
        if filter.is_empty() {
            continue;
        }
        if !raw_seen.iter().any(|f| f == &filter) {
            raw_seen.push(filter.clone());
        }
        let lower = filter.to_ascii_lowercase();
        let is_a2dp = is_bt_a2dp_filter(&lower);
        let is_hfp = is_bt_hfp_filter(&lower);
        let include = if is_hfp {
            handsfree_only || !lock
        } else {
            !handsfree_only && is_a2dp
        };
        if include && !filters.iter().any(|f| f == &filter) {
            filters.push(filter);
        }
    }
    if filters.is_empty() && container_matched {
        return Err(format!(
            "device ContainerId matched but no usable Bluetooth audio KS filter (raw filters seen: [{}])",
            raw_seen.join(", ")
        ));
    }
    Ok(filters)
}

/// Send one KSPROPERTY one-shot to a single KS audio filter.
fn send_oneshot(
    enumerator: &IMMDeviceEnumerator,
    filter: &str,
    reconnect: bool,
) -> windows::core::Result<()> {
    let wide: Vec<u16> = filter.encode_utf16().chain(std::iter::once(0)).collect();
    let device = unsafe { enumerator.GetDevice(PCWSTR(wide.as_ptr()))? };
    let control: IKsControl = unsafe { device.Activate(CLSCTX_ALL, None)? };
    // KSPROPERTY { Set, Id, Flags } is 16 + 4 + 4 bytes, identical to KSIDENTIFIER.
    #[repr(C)]
    struct KsProperty {
        set: WinGuid,
        id: u32,
        flags: u32,
    }
    let prop = KsProperty {
        set: KSPROPSETID_BtAudio,
        id: if reconnect {
            KSPROPERTY_ONESHOT_RECONNECT.0 as u32
        } else {
            KSPROPERTY_ONESHOT_DISCONNECT.0 as u32
        },
        flags: KSPROPERTY_TYPE_GET,
    };
    let mut returned = 0u32;
    unsafe {
        control.KsProperty(
            &prop as *const KsProperty as *const KSIDENTIFIER,
            size_of::<KsProperty>() as u32,
            std::ptr::null_mut(),
            0,
            &mut returned,
        )?;
    }
    Ok(())
}

/// Windows' own record of a paired device: its friendly name and Class of Device.
/// Authoritative when it exists — it is what Windows shows the user — but it only
/// covers devices paired to THIS machine, so a phone sharing the AirPods with us
/// usually is not in here.
pub fn paired_device(addr: u64) -> Option<(String, u32)> {
    unsafe { device_info(addr).map(|d| (utf16_name(&d.szName), d.ulClassofDevice)) }
}

/// Map a Bluetooth Class of Device to the icon kind the UI understands.
/// Major device class is bits 8..12; the minor class refines Computer and Wearable.
pub fn kind_from_cod(cod: u32) -> &'static str {
    let major = (cod >> 8) & 0x1F;
    let minor = (cod >> 2) & 0x3F;
    match major {
        0x01 => match minor {
            0x03 | 0x04 => "laptop", // laptop / handheld PC
            _ => "pc",
        },
        0x02 => "phone",
        0x04 => "audio",
        0x07 => match minor {
            0x02 => "watch",
            _ => "unknown",
        },
        _ => "unknown",
    }
}

/// Every local Bluetooth radio address. Needed to read the AirPods' "connected
/// devices" list (AAP 0x2E): an address in it that is NOT one of ours is another
/// host sharing the buds with us. Returns all of them because a machine can have
/// more than one adapter and we do not know which one the buds are paired through.
pub fn local_radio_addresses() -> Vec<u64> {
    unsafe {
        let mut out = Vec::new();
        let mut rparams: BLUETOOTH_FIND_RADIO_PARAMS = zeroed();
        rparams.dwSize = size_of::<BLUETOOTH_FIND_RADIO_PARAMS>() as u32;
        let mut hradio: HANDLE = std::ptr::null_mut();
        let hfind = BluetoothFindFirstRadio(&rparams, &mut hradio);
        if hfind.is_null() {
            return out;
        }
        loop {
            let mut info: BLUETOOTH_RADIO_INFO = zeroed();
            info.dwSize = size_of::<BLUETOOTH_RADIO_INFO>() as u32;
            if BluetoothGetRadioInfo(hradio, &mut info) == 0 {
                out.push(info.address.Anonymous.ullLong);
            }
            CloseHandle(hradio);
            hradio = std::ptr::null_mut();
            if BluetoothFindNextRadio(hfind, &mut hradio) == 0 {
                break;
            }
        }
        BluetoothFindRadioClose(hfind);
        out
    }
}

/// Serializes the audio-service toggles, and lets a newer request cancel an older
/// one that is still queued behind it.
///
/// `BluetoothSetServiceState` blocks for seconds, so two unsynchronized calls
/// race: a DISABLE issued *before* an ENABLE can complete *after* it, which
/// leaves the AirPods connected on AAP with their audio services switched off —
/// no sound, and nothing left to notice or undo it. Observed in daemon.log:
///
///   08:47:49 cmd received: Disconnect          -> queues DISABLE
///   08:47:50 ble: AirPods nearby -> auto-connecting -> queues ENABLE
///   08:47:56 bt: auto-connect audio = true     <- ENABLE done
///   08:48:01 bt: disconnect audio = true       <- DISABLE done 4 s LATER
///
/// One gate plus a monotonic intent counter fixes the ordering: the newest
/// request wins and every request it overtook is dropped before it can run.
static AUDIO_GATE: Mutex<()> = Mutex::new(());
static AUDIO_INTENT: AtomicU64 = AtomicU64::new(0);

/// Ask the OS to connect/disconnect the AirPods' audio, serialized against every
/// other such request. Returns `None` when a newer request superseded this one
/// while it waited for the gate (nothing was sent), else `Some(ok)` from
/// `set_audio_connected`. Blocks — call it off the session thread.
pub fn request_audio(mac: u64, connect: bool) -> Option<bool> {
    queue_audio(mac, connect)()
}

// Assign the sequence number on the caller, before thread scheduling can
// reverse the order of a codec reconnect and a subsequent user disconnect.
pub fn queue_audio(mac: u64, connect: bool) -> impl FnOnce() -> Option<bool> {
    let mine = AUDIO_INTENT.fetch_add(1, Ordering::SeqCst) + 1;
    move || {
        let _gate = AUDIO_GATE.lock().unwrap_or_else(|e| e.into_inner());
        if AUDIO_INTENT.load(Ordering::SeqCst) != mine {
            return None;
        }
        Some(set_audio_connected(mac, connect))
    }
}

#[test]
fn issue06_newer_disconnect_supersedes_unscheduled_reconnect() {
    let stale = queue_audio(0, true);
    let _newer = queue_audio(0, false);
    assert_eq!(stale(), None); // neither request reaches Windows
}

/// True if Windows currently holds a **classic link** to this device.
///
/// The `BLUETOOTH_DEVICE_SEARCH_PARAMS` flags are OR'd filters, so asking only
/// for `fReturnConnected` returns only currently-connected devices. This is NOT
/// what `find_airpods()` does: it also passes `fReturnRemembered`, so it matches
/// a merely *paired* device and can never be used as a liveness check.
pub fn is_connected(mac: u64) -> bool {
    unsafe {
        let mut params: BLUETOOTH_DEVICE_SEARCH_PARAMS = zeroed();
        params.dwSize = size_of::<BLUETOOTH_DEVICE_SEARCH_PARAMS>() as u32;
        params.fReturnConnected = 1;
        let mut info: BLUETOOTH_DEVICE_INFO = zeroed();
        info.dwSize = size_of::<BLUETOOTH_DEVICE_INFO>() as u32;
        let h = BluetoothFindFirstDevice(&params, &mut info);
        if h.is_null() {
            return false;
        }
        let mut connected = false;
        loop {
            if info.Address.Anonymous.ullLong == mac && info.fConnected != 0 {
                connected = true;
                break;
            }
            info.dwSize = size_of::<BLUETOOTH_DEVICE_INFO>() as u32;
            if BluetoothFindNextDevice(h, &mut info) == 0 {
                break;
            }
        }
        BluetoothFindDeviceClose(h);
        connected
    }
}

/// Look up a paired device's `BLUETOOTH_DEVICE_INFO` by its 48-bit address.
unsafe fn device_info(mac: u64) -> Option<BLUETOOTH_DEVICE_INFO> {
    let mut params: BLUETOOTH_DEVICE_SEARCH_PARAMS = zeroed();
    params.dwSize = size_of::<BLUETOOTH_DEVICE_SEARCH_PARAMS>() as u32;
    params.fReturnAuthenticated = 1;
    params.fReturnRemembered = 1;
    params.fReturnConnected = 1;
    let mut info: BLUETOOTH_DEVICE_INFO = zeroed();
    info.dwSize = size_of::<BLUETOOTH_DEVICE_INFO>() as u32;
    let h = BluetoothFindFirstDevice(&params, &mut info);
    if h.is_null() {
        return None;
    }
    let mut found = None;
    loop {
        if info.Address.Anonymous.ullLong == mac {
            found = Some(info);
            break;
        }
        info.dwSize = size_of::<BLUETOOTH_DEVICE_INFO>() as u32;
        if BluetoothFindNextDevice(h, &mut info) == 0 {
            break;
        }
    }
    BluetoothFindDeviceClose(h);
    found
}

fn utf16_name(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// Name patterns of Apple-chip audio devices that speak the AAP protocol — not
/// just AirPods but Beats too (Powerbeats, Beats Fit Pro, Studio Buds, Solo,
/// Studio3, Flex…), which share the same H1/W1 chip and endpoint. Matched
/// case-insensitively against the paired device's name.
const AAP_NAME_HINTS: &[&str] = &["airpod", "beats"];

/// Bluetooth addresses of every device Windows has published the AAP service for,
/// i.e. every devnode under `Enum\BTHENUM\{74ec2172-...}_VID&...`. Those are the
/// devices our AAP driver binds to, whatever the user has named them. The address
/// is the 12 hex digits before `_C00000000` in the instance id, e.g.
/// `7&3549f023&2&282D7FB83C8B_C00000000`. Readable without admin.
fn aap_service_addresses() -> Vec<u64> {
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_LOCAL_MACHINE, KEY_READ, RegCloseKey, RegEnumKeyExW, RegOpenKeyExW,
    };
    const BTHENUM: &str = r"SYSTEM\CurrentControlSet\Enum\BTHENUM";
    const AAP_PREFIX: &str = "{74ec2172-0bad-4d01-8f77-997b2be0722a}";

    unsafe fn subkeys(key: HKEY) -> Vec<String> {
        let mut out = Vec::new();
        let mut buf = [0u16; 256];
        let mut i = 0;
        loop {
            let mut len = buf.len() as u32;
            let r = RegEnumKeyExW(
                key, i, buf.as_mut_ptr(), &mut len,
                std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(),
            );
            if r != 0 {
                break;
            }
            out.push(String::from_utf16_lossy(&buf[..len as usize]));
            i += 1;
        }
        out
    }
    unsafe fn open(parent: HKEY, path: &str) -> Option<HKEY> {
        let w: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        let mut k: HKEY = std::ptr::null_mut();
        (RegOpenKeyExW(parent, w.as_ptr(), 0, KEY_READ, &mut k) == 0).then_some(k)
    }

    let mut addrs = Vec::new();
    unsafe {
        let Some(root) = open(HKEY_LOCAL_MACHINE, BTHENUM) else { return addrs };
        for dev in subkeys(root) {
            if !dev.to_ascii_lowercase().starts_with(AAP_PREFIX) {
                continue;
            }
            if let Some(k) = open(root, &dev) {
                for inst in subkeys(k) {
                    let upper = inst.to_ascii_uppercase();
                    if let Some(pos) = upper.rfind("_C00000000") {
                        if pos >= 12 {
                            if let Ok(a) = u64::from_str_radix(&upper[pos - 12..pos], 16) {
                                if a != 0 && !addrs.contains(&a) {
                                    addrs.push(a);
                                }
                            }
                        }
                    }
                }
                RegCloseKey(k);
            }
        }
        RegCloseKey(root);
    }
    addrs
}

/// (address, display name) of the paired AirPods. Prefers a paired device that
/// has the AAP service (see `aap_service_addresses`), so AirPods renamed to
/// anything still work; falls back to a name match (AirPods / Beats) for when the
/// AAP devnode isn't there yet. The Windows " - Find My" suffix is stripped for
/// display.
pub fn find_airpods() -> Option<(u64, String)> {
    let aap = aap_service_addresses();
    let clean = |name: &str| {
        let n = name.trim_end_matches("- Find My").trim_end_matches(" -").trim();
        if n.is_empty() { "AirPods".to_string() } else { n.to_string() }
    };
    let mut by_service = None;
    let mut by_name = None;
    unsafe {
        let mut params: BLUETOOTH_DEVICE_SEARCH_PARAMS = zeroed();
        params.dwSize = size_of::<BLUETOOTH_DEVICE_SEARCH_PARAMS>() as u32;
        params.fReturnAuthenticated = 1;
        params.fReturnRemembered = 1;
        params.fReturnConnected = 1;
        params.fReturnUnknown = 1;

        let mut info: BLUETOOTH_DEVICE_INFO = zeroed();
        info.dwSize = size_of::<BLUETOOTH_DEVICE_INFO>() as u32;

        let h = BluetoothFindFirstDevice(&params, &mut info);
        if h.is_null() {
            return None;
        }
        loop {
            let addr = info.Address.Anonymous.ullLong;
            let name = utf16_name(&info.szName);
            if by_service.is_none() && aap.contains(&addr) {
                by_service = Some((addr, clean(&name)));
            }
            let lname = name.to_lowercase();
            if by_name.is_none() && AAP_NAME_HINTS.iter().any(|h| lname.contains(h)) {
                by_name = Some((addr, clean(&name)));
            }
            info.dwSize = size_of::<BLUETOOTH_DEVICE_INFO>() as u32;
            if by_service.is_some() || BluetoothFindNextDevice(h, &mut info) == 0 {
                break;
            }
        }
        BluetoothFindDeviceClose(h);
    }
    by_service.or(by_name)
}

#[cfg(test)]
mod tests {
    use super::{is_bt_a2dp_filter, is_bt_hfp_filter};

    // Classic BTHENUM (A2DP) endpoint.
    const BTHENUM: &str =
        r"{2}.\\?\bthenum#{0000110b-0000-1000-8000-00805f9b34fb}_dev_vid&0100_rev&0001_5&da38810&1&0000#{6994ad04-93ef-11d0-a3cc-00a0c9223196}\a2dp_source";

    // Intel SST Bluetooth-Audio-Offload render filter (ACTIVE A2DP endpoint).
    const INTEL_SST: &str =
        r"{2}.\\?\intelaudio#ctlr_dev_7e28&linktype_03&devtype_00&ven_8086&dev_ae30&subsys_380217aa&rev_0001#5&da38810&1&0000#{6994ad04-93ef-11d0-a3cc-00a0c9223196}\intcbtwaverender_00000000b0689131_0";

    // Classic BTHHFENUM (Hands-Free) endpoint.
    const BTHHFENUM: &str =
        r"{2}.\\?\bthhfenum#{0000111e-0000-1000-8000-00805f9b34fb}_dev_vid&0100_rev&0001_5&da38810&1&0000#{6994ad04-93ef-11d0-a3cc-00a0c9223196}\hfp";

    // Plain onboard Intel/Realtek codec — must NOT be mistaken for BT audio.
    const ONBOARD: &str =
        r"{2}.\\?\intelaudio#func_01&ven_10ec&dev_0256&subsys_10280a76&rev_1000#4&2b1e5f0&0&0001#{6994ad04-93ef-11d0-a3cc-00a0c9223196}\rtopology";

    #[test]
    fn a2dp_matches_classic_bthenum() {
        assert!(is_bt_a2dp_filter(BTHENUM));
        assert!(!is_bt_hfp_filter(BTHENUM));
    }

    #[test]
    fn a2dp_matches_intel_sst_offload_render() {
        assert!(is_bt_a2dp_filter(INTEL_SST));
        assert!(!is_bt_hfp_filter(INTEL_SST));
    }

    #[test]
    fn hfp_matches_bthhfenum_only() {
        assert!(is_bt_hfp_filter(BTHHFENUM));
        assert!(!is_bt_a2dp_filter(BTHHFENUM));
    }

    #[test]
    fn onboard_intelaudio_is_not_bt_audio() {
        assert!(!is_bt_a2dp_filter(ONBOARD));
        assert!(!is_bt_hfp_filter(ONBOARD));
    }
}
