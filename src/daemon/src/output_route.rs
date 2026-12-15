//! Fast render routing for games following the Windows default output.
//! Keep the Bluetooth session intact and leave the communications role alone.
use crate::{bt, log};
use std::time::{Duration, Instant};
use windows::core::{IUnknown, IUnknown_Vtbl, Interface, GUID, HRESULT, PCWSTR};
use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::Win32::Media::Audio::{
    eConsole, eMultimedia, eRender, ERole, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
    DEVICE_STATE_ACTIVE,
};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL};

pub const UNKNOWN: u16 = 0;
pub const CASE: u16 = 1;
pub const OUT: u16 = 2;

/// Recency window for restoring the previous output on case return.
const AUDIO_HOLD: Duration = Duration::from_secs(3);

// Windows' PolicyConfig COM interface is not part of the public SDK. Bind
// only this IID and fall back to normal Windows routing on any failure.
#[repr(transparent)]
#[derive(Clone)]
struct Policy(IUnknown);
#[repr(C)]
struct PolicyVtable {
    base: IUnknown_Vtbl,
    // Mix/device formats (4), processing period (2), share mode (2), properties (2).
    unused: [usize; 10],
    set_default: unsafe extern "system" fn(*mut std::ffi::c_void, PCWSTR, ERole) -> HRESULT,
}
unsafe impl Interface for Policy {
    type Vtable = PolicyVtable;
    const IID: GUID = GUID::from_u128(0xf8679f50_850a_41cf_9c72_430f290290c8);
}
const POLICY_CLASS: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);

fn id(dev: &IMMDevice) -> Option<String> {
    unsafe {
        let p = dev.GetId().ok()?;
        let text = p.to_string().ok();
        CoTaskMemFree(Some(p.as_ptr().cast()));
        text
    }
}

fn defaults(en: &IMMDeviceEnumerator) -> Option<String> {
    unsafe {
        let console = id(&en.GetDefaultAudioEndpoint(eRender, eConsole).ok()?)?;
        let media = id(&en.GetDefaultAudioEndpoint(eRender, eMultimedia).ok()?)?;
        (console == media).then_some(console)
    }
}

fn set(policy: &Policy, target: &str, role: ERole) -> bool {
    let wide: Vec<_> = target.encode_utf16().chain([0]).collect();
    unsafe { (policy.vtable().set_default)(policy.as_raw(), PCWSTR(wide.as_ptr()), role).is_ok() }
}

// On some devices Windows follows the console role for multimedia. Writing
// the same endpoint again can notify applications again during stream startup.
fn apply_roles(
    from: &str,
    to: &str,
    mut read: impl FnMut(ERole) -> Option<String>,
    mut write: impl FnMut(&str, ERole) -> bool,
) -> bool {
    let console = read(eConsole);
    let media = read(eMultimedia);
    if console.as_deref() == Some(to) && media.as_deref() == Some(to) {
        return true;
    }
    if console.as_deref() != Some(from) || media.as_deref() != Some(from) || !write(to, eConsole) {
        return false;
    }
    if read(eConsole).as_deref() != Some(to) {
        return false;
    }
    let media = read(eMultimedia);
    if media.as_deref() == Some(to) {
        return true;
    }
    if media.as_deref() != Some(from) {
        return false;
    }
    if write(to, eMultimedia) {
        return true;
    }
    if read(eConsole).as_deref() == Some(to) && read(eMultimedia).as_deref() == Some(from) {
        write(from, eConsole);
    }
    false
}

fn change(en: &IMMDeviceEnumerator, from: &str, to: &str) -> bool {
    let wide: Vec<_> = to.encode_utf16().chain([0]).collect();
    unsafe {
        let Ok(target) = en.GetDevice(PCWSTR(wide.as_ptr())) else {
            return false;
        };
        if target.GetState() != Ok(DEVICE_STATE_ACTIVE) {
            return false;
        }
        let Ok(policy) = CoCreateInstance::<_, Policy>(&POLICY_CLASS, None, CLSCTX_ALL) else {
            return false;
        };
        let mut writes = 0;
        let ok = apply_roles(
            from,
            to,
            |role| id(&en.GetDefaultAudioEndpoint(eRender, role).ok()?),
            |target, role| {
                writes += 1;
                set(&policy, target, role)
            },
        );
        log(&format!(
            "output: default role writes={writes} accepted={ok}"
        ));
        ok
    }
}

fn active_pair(en: &IMMDeviceEnumerator, container: GUID) -> Option<Option<String>> {
    unsafe {
        let devices = en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE).ok()?;
        let mut found = None;
        for i in 0..devices.GetCount().ok()? {
            let dev = devices.Item(i).ok()?;
            if bt::endpoint_container(&dev) == Some(container) {
                // Ambiguous render devices: never guess which one is stereo.
                if found.is_some() {
                    return None;
                }
                found = Some(id(&dev)?);
            }
        }
        Some(found)
    }
}

#[derive(Default)]
pub struct Output {
    previous: Option<String>,
    container: Option<GUID>,
    last_scan: Option<Instant>,
    wear: u16,
    pending: Option<Instant>,
    switched: bool,
    last_audio: Option<Instant>,
    last_default: Option<String>,
    probe: Option<Instant>,
    requested: bool,
    retried_change: bool,
    ready: Option<bool>,
    /// Whether the previous sample saw real audio, including during protection. Used to
    /// detect a fresh playback start after the 12 s wear window expired or
    /// after protection (phone audio / mic) cleared (Issue 02).
    was_audible: bool,
    /// Last observed `on_buds` state while connected and wearing (`OUT`).
    last_on_buds: Option<bool>,
    /// User manually moved Windows default output away from AirPods while
    /// wearing them — do not override until the next wear edge or disconnect.
    user_moved_away: bool,
}

#[derive(Debug, PartialEq)]
enum Route {
    Wait,
    Stop,
    Computer,
    Buds,
    RequestStereo,
}

fn decide(
    wear: u16,
    on_buds: bool,
    on_previous: bool,
    active: bool,
    audio: bool,
    switched: bool,
    request_allowed: bool,
) -> Route {
    if !on_buds && !on_previous {
        return Route::Stop;
    }
    match wear {
        CASE if on_buds && audio => Route::Computer,
        OUT if on_buds => Route::Stop,
        OUT if active && (audio || switched) => Route::Buds,
        OUT if !active && audio && request_allowed => Route::RequestStereo,
        _ => Route::Wait,
    }
}

impl Output {
    // A confirmed change of source after our own playback request is a
    // separate trigger from the audio meter edge. Respect manual output.
    pub fn local_claim_accepted(&mut self, now: Instant) {
        if self.wear == OUT && !self.user_moved_away && self.pending.is_none() {
            self.pending = Some(now);
            self.requested = false;
            self.retried_change = false;
        }
    }

    fn change_result(&mut self, ok: bool, now: Instant) {
        self.probe = Some(now);
        // Retry once on the next sample with fresh defaults and device state.
        // Do not extend the original deadline or fight a manual override.
        if ok || self.retried_change {
            self.pending = None;
        } else {
            self.retried_change = true;
        }
    }

    /// Pure state transition executed before COM I/O: tracks wear edges,
    /// protection, 12 s / 4 s windows, and delayed playback re-arming (Issue 02).
    /// Returns `false` when the tick should return early before COM checks.
    fn advance_state(
        &mut self,
        connected: bool,
        wear: u16,
        enabled: bool,
        audible: bool,
        protected: bool,
        now: Instant,
    ) -> bool {
        let wear = if connected && enabled { wear } else { UNKNOWN };
        let edge = self.wear != wear;
        if edge {
            self.wear = wear;
            self.pending = (wear != UNKNOWN).then_some(now);
            self.requested = false;
            self.retried_change = false;
            self.user_moved_away = false;
            self.last_on_buds = None;
        }
        if !enabled || protected {
            self.pending = None;
            self.last_audio = None;
            self.switched = false;
            // Keep sampling during phone playback / mic use. The end of
            // protection is not itself evidence that PC playback started.
            self.was_audible = enabled && connected && audible;
            if !enabled {
                self.previous = None;
                self.user_moved_away = false;
                self.last_on_buds = None;
            }
            return false;
        }
        if audible {
            self.last_audio = Some(now);
        }
        let window = Duration::from_secs(if wear == OUT { 12 } else { 4 });
        if self
            .pending
            .is_some_and(|t| now.saturating_duration_since(t) > window)
        {
            self.pending = None;
        }
        // Issue 02: if the initial 12 s OUT window expired while silent, or a
        // previous protection (phone audio / mic) cleared `pending`, re-arm a
        // fresh switch window when the user starts new PC playback — unless
        // they manually moved Windows default output off the AirPods.
        if connected
            && wear == OUT
            && self.pending.is_none()
            && !self.user_moved_away
            && audible
            && !self.was_audible
        {
            self.pending = Some(now);
            self.requested = false;
            self.retried_change = false;
        }
        self.was_audible = audible;
        edge || self.pending.is_some()
            || self.probe.is_some()
            || !self
                .last_scan
                .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(1))
    }

    /// Track whether the user manually moved Windows' default output away from
    /// the AirPods while wearing them (`OUT`), so delayed playback never fights
    /// an explicit manual choice.
    ///
    /// `sample` is `None` when there is no valid observation (the AirPods
    /// render endpoint vanished, or the default roles disagreed). That is not a
    /// user choice, so it must not be recorded as a manual switch (Issue 02).
    fn observe_default(&mut self, connected: bool, sample: Option<bool>) {
        if !connected || self.wear != OUT {
            self.last_on_buds = None;
            return;
        }
        let Some(on_buds) = sample else {
            // Forget the stale `on_buds` value: when the endpoint comes back,
            // its first usable sample must not look like a true -> false edge.
            self.last_on_buds = None;
            return;
        };
        if self.last_on_buds == Some(true) && !on_buds && !self.switched {
            self.user_moved_away = true;
            self.pending = None;
        }
        self.last_on_buds = Some(on_buds);
    }

    // Called by the playback thread. No COM work in the AAP receive loop.
    pub fn tick(
        &mut self,
        mac: u64,
        connected: bool,
        wear: u16,
        enabled: bool,
        audible: bool,
        protected: bool,
        now: Instant,
    ) {
        if !self.advance_state(connected, wear, enabled, audible, protected, now) {
            return;
        }
        let wear = self.wear;
        self.last_scan = Some(now);
        let Some(container) = self.container.or_else(|| bt::find_container_id(mac)) else {
            self.observe_default(connected, None);
            return;
        };
        self.container = Some(container);
        let Ok(en) = (unsafe {
            CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
        }) else {
            self.observe_default(connected, None);
            return;
        };
        let Some(current) = defaults(&en) else {
            self.observe_default(connected, None);
            return;
        };
        let Some(target) = active_pair(&en, container) else {
            self.observe_default(connected, None);
            return;
        };
        // The inner `None` (endpoint temporarily gone) yields no sample, so a
        // brief disappearance is never mistaken for a manual switch away.
        let sample = target.as_ref().map(|endpoint| endpoint == &current);
        let on_buds = sample.unwrap_or(false);
        self.observe_default(connected, sample);
        if self.ready != Some(target.is_some()) || self.last_default.as_ref() != Some(&current) {
            log(&format!(
                "output: Windows default airpods={on_buds} endpoint_active={}",
                target.is_some()
            ));
            self.ready = Some(target.is_some());
            self.last_default = Some(current.clone());
            self.probe = Some(now);
        }
        if let Some(t) = self.probe {
            let peak = unsafe {
                en.GetDefaultAudioEndpoint(eRender, eConsole)
                    .and_then(|dev| dev.Activate::<IAudioMeterInformation>(CLSCTX_ALL, None))
                    .and_then(|m| m.GetPeakValue())
                    .unwrap_or_default()
            };
            if peak > 0.001 {
                log(&format!("output: default signal airpods={on_buds}"));
                self.probe = None;
            } else if now.saturating_duration_since(t) >= Duration::from_secs(5) {
                self.probe = None;
            }
        }
        if !connected {
            if target.is_none()
                && self.previous.as_ref() != Some(&current)
                && !bt::is_connected(mac)
                && unsafe { en.GetDefaultAudioEndpoint(eRender, eConsole) }.is_ok_and(|dev| {
                    id(&dev).as_ref() == Some(&current)
                        && unsafe { dev.GetState() } == Ok(DEVICE_STATE_ACTIVE)
                        && bt::endpoint_container(&dev).is_some_and(|g| g != container)
                })
            {
                self.switched = false;
                self.previous = Some(current);
                log("output: saved previous Windows output");
            }
            return;
        }
        let Some(started) = self.pending else { return };
        let Some(previous) = &self.previous else {
            self.pending = None;
            return;
        };
        let has_audio = self
            .last_audio
            .is_some_and(|t| now.saturating_duration_since(t) <= AUDIO_HOLD);
        // AVDTP can already be streaming while Windows is still publishing
        // the endpoint. Allow that to finish before a single recovery request.
        let request_allowed = !self.requested
            && bt::stereo_lock()
            && now.saturating_duration_since(started) >= Duration::from_secs(2);
        match decide(
            wear,
            on_buds,
            current == *previous,
            target.is_some(),
            has_audio,
            self.switched,
            request_allowed,
        ) {
            Route::Wait => {}
            Route::Stop => {
                self.pending = None;
                self.switched = false;
            }
            Route::Computer => {
                self.switched = change(&en, &current, previous);
                self.change_result(self.switched, now);
                log(&format!(
                    "output: both cased, restore previous output accepted={}",
                    self.switched
                ));
            }
            Route::Buds => {
                let ok = change(&en, previous, target.as_deref().unwrap());
                self.change_result(ok, now);
                if self.pending.is_none() {
                    self.switched = false;
                }
                log(&format!(
                    "output: bud removed, select AirPods accepted={ok}"
                ));
            }
            Route::RequestStereo => {
                self.requested = true;
                log("output: bud out, requesting missing stereo endpoint once");
                std::thread::spawn(move || {
                    let ok = bt::ks_oneshot_audio(mac, true, false).is_ok();
                    log(&format!("output: stereo request accepted={ok}"));
                });
            }
        }
    }
}

#[cfg(test)]
mod role_tests;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn continuous_game_follows_both_directions() {
        assert_eq!(
            decide(CASE, true, false, true, true, false, false),
            Route::Computer
        );
        assert_eq!(
            decide(CASE, false, true, true, true, true, true),
            Route::Wait
        );
        assert_eq!(
            decide(OUT, false, true, true, true, false, false),
            Route::Buds
        );
        assert_eq!(
            decide(OUT, true, false, true, true, true, false),
            Route::Stop
        );
    }
    #[test]
    fn leave_manual_choice_and_silence_alone() {
        assert_eq!(
            decide(OUT, false, false, true, true, true, true),
            Route::Stop
        );
        assert_eq!(
            decide(OUT, false, true, true, false, false, true),
            Route::Wait
        );
        assert_eq!(
            decide(CASE, true, false, true, false, false, true),
            Route::Wait
        );
        assert_eq!(
            decide(OUT, false, true, true, false, true, true),
            Route::Buds
        );
    }
    #[test]
    fn missing_endpoint_request_is_gated() {
        assert_eq!(
            decide(OUT, false, true, false, true, false, true),
            Route::RequestStereo
        );
        assert_eq!(
            decide(OUT, false, true, false, true, false, false),
            Route::Wait
        );
        assert_eq!(
            decide(CASE, false, true, false, true, false, true),
            Route::Wait
        );
    }
    #[test]
    fn retry_once_preserves_original_deadline() {
        let t = Instant::now();
        let mut out = Output {
            pending: Some(t),
            ..Output::default()
        };
        out.change_result(false, t + Duration::from_millis(120));
        assert_eq!(out.pending, Some(t));
        out.change_result(false, t + Duration::from_millis(240));
        assert!(out.pending.is_none());
        let mut out = Output {
            pending: Some(t),
            ..Output::default()
        };
        out.change_result(true, t);
        assert!(out.pending.is_none());
    }
    #[test]
    fn protection_cancels_pending_change_before_com() {
        let t = Instant::now();
        let mut out = Output::default();
        out.tick(0, true, OUT, true, true, true, t);
        assert!(out.pending.is_none());
        out.tick(0, true, CASE, false, true, false, t);
        assert!(out.pending.is_none());
    }

    #[test]
    fn issue02_protection_ending_does_not_start_continuous_audio() {
        let t = Instant::now();
        for already_playing in [true, false] {
            let mut out = Output::default();
            out.advance_state(true, OUT, true, already_playing, false, t);
            for sec in [1, 20] {
                out.advance_state(true, OUT, true, true, true, t + Duration::from_secs(sec));
            }
            let end = t + Duration::from_secs(21);
            out.advance_state(true, OUT, true, true, false, end);
            assert!(out.pending.is_none());
            out.local_claim_accepted(end);
            assert_eq!(out.pending, Some(end));
        }
    }

    #[test]
    fn issue02_endpoint_loss_and_manual_switch_are_distinct() {
        let t = Instant::now();
        let mut out = Output::default();
        out.advance_state(true, OUT, true, true, false, t);
        out.observe_default(true, Some(true));
        out.pending = None;
        out.observe_default(true, None);
        out.observe_default(true, Some(false));
        assert!(!out.user_moved_away);
        out.advance_state(true, OUT, true, false, false, t + Duration::from_secs(1));
        out.advance_state(true, OUT, true, true, false, t + Duration::from_secs(2));
        assert!(out.pending.is_some());
        out.observe_default(true, Some(true));
        out.observe_default(true, Some(false));
        out.local_claim_accepted(t + Duration::from_secs(3));
        assert!(out.user_moved_away && out.pending.is_none());
    }

    #[test]
    fn issue02_delayed_playback_after_13s_silence_rearms_and_selects_buds() {
        let t = Instant::now();
        let mut out = Output {
            previous: Some("speakers".into()),
            ..Output::default()
        };
        // Put buds on while silent; 12 s window starts.
        assert!(out.advance_state(true, OUT, true, false, false, t));
        out.observe_default(true, Some(false));
        assert_eq!(out.pending, Some(t));
        // Stay silent for 13 s -> original 12 s window expires.
        let t13 = t + Duration::from_secs(13);
        out.advance_state(true, OUT, true, false, false, t13);
        assert!(out.pending.is_none());
        // Start PC playback at 14 s -> re-arms pending and chooses Buds.
        let t14 = t + Duration::from_secs(14);
        assert!(out.advance_state(true, OUT, true, true, false, t14));
        assert_eq!(out.pending, Some(t14));
        assert_eq!(
            decide(out.wear, false, true, true, true, out.switched, false),
            Route::Buds
        );
    }

    #[test]
    fn issue02_playback_after_protection_clears_rearms_but_respects_manual_override() {
        let t = Instant::now();
        let mut out = Output {
            previous: Some("speakers".into()),
            ..Output::default()
        };
        // Buds removed while phone is playing / mic active -> protected cancels pending.
        assert!(!out.advance_state(true, OUT, true, false, true, t));
        assert!(out.pending.is_none());
        // Phone stops (protected=false), still silent.
        let t5 = t + Duration::from_secs(5);
        out.advance_state(true, OUT, true, false, false, t5);
        out.observe_default(true, Some(false));
        assert!(out.pending.is_none());
        // PC starts playing -> re-arms and selects Buds.
        let t6 = t + Duration::from_secs(6);
        assert!(out.advance_state(true, OUT, true, true, false, t6));
        assert_eq!(out.pending, Some(t6));
        assert_eq!(
            decide(out.wear, false, true, true, true, out.switched, false),
            Route::Buds
        );

        // Once on AirPods, if the user manually moves Windows default back to speakers,
        // a later PC playback must NOT override their manual choice.
        out.observe_default(true, Some(true));
        out.pending = None;
        out.observe_default(true, Some(false));
        assert!(out.user_moved_away);
        out.advance_state(true, OUT, true, false, false, t + Duration::from_secs(8));
        out.advance_state(true, OUT, true, true, false, t + Duration::from_secs(9));
        assert!(
            out.pending.is_none(),
            "must not override manual output switch"
        );

        // Disabled auto-switch must also never arm.
        let mut disabled = Output {
            previous: Some("speakers".into()),
            ..Output::default()
        };
        assert!(!disabled.advance_state(true, OUT, false, true, false, t));
        assert!(disabled.pending.is_none());
    }
    #[test]
    #[ignore = "requires interactive Windows audio session, no changes"]
    fn policy_available_read_only() {
        crate::volume::init();
        unsafe {
            let _: Policy = CoCreateInstance(&POLICY_CLASS, None, CLSCTX_ALL).unwrap();
            let en: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).unwrap();
            assert!(defaults(&en).is_some());
        }
    }
}
