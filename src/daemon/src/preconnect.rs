//! BLE 出仓预连接纯状态机：无 I/O，now 由调用方传入。
//!
//! 仅在确认“已出仓”（`!both_in_case` 且至少一只非充电耳机上报电量）时触发，
//! 不在“开盖仍在仓”（`both_in_case == true`）阶段提前建链，避免 PC 抢占
//! Slot #1 阻断 iPhone 自动回连并引发后续 `reason 0x14` 踢出。
use crate::le::ProximityData;
use std::time::{Duration, Instant};

const CONFIRM_WINDOW: Duration = Duration::from_millis(2000); // 连续两帧短窗口
const IN_CASE_STABLE: Duration = Duration::from_secs(3); // 稳定回仓时长
const ABSENT_RESET: Duration = Duration::from_secs(45); // 长时间消失阈值

#[derive(Default, PartialEq, Eq)]
enum Attempt {
    #[default]
    Ready,
    Exit,
}

#[derive(Default)]
pub(crate) struct Preconnect {
    model: Option<u16>,
    confirm: Option<Instant>,
    attempt: Attempt,
    in_case_since: Option<Instant>,
    last_seen: Option<Instant>,
    lid_was_open: bool,
    deferred: Option<Instant>,
    unavailable_pending: bool,
    unavailable_retried: bool,
}

impl Preconnect {
    // Use the ordinary case-exit validation while the bridge starts. Only a
    // confirmed exit edge is deferred, never an in-case or ambiguous frame.
    pub(crate) fn observe_for_bridge(
        &mut self,
        now: Instant,
        advert: &ProximityData,
        eligible: bool,
        waiting: bool,
    ) -> bool {
        if self.deferred.is_some()
            && (!eligible || advert.both_in_case || self.model != Some(advert.model_id))
        {
            self.clear_unavailable();
        }
        let trigger = self.observe(now, advert, eligible);
        if trigger && waiting {
            self.deferred = Some(now);
            false
        } else {
            trigger
        }
    }

    pub(crate) fn take_deferred_at(&mut self, now: Instant, allowed: bool) -> Option<Instant> {
        let at = self.deferred.take()?;
        if allowed && now.saturating_duration_since(at) <= Duration::from_secs(30) {
            return Some(at);
        }
        self.attempt = Attempt::Ready;
        self.lid_was_open = false;
        self.confirm = None;
        None
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn take_deferred(&mut self, now: Instant, allowed: bool) -> bool {
        self.take_deferred_at(now, allowed).is_some()
    }

    /// Re-defer an already triggered case-exit if the bridge went offline
    /// during the phone head-start delay before paging began.
    pub(crate) fn defer_at(&mut self, at: Instant) {
        if self.attempt == Attempt::Exit && self.deferred.is_none() {
            self.deferred = Some(at);
        }
    }

    /// Re-arm the state machine when a delayed case-exit preconnect is
    /// cancelled before paging (for example, buds returned to the case during
    /// the phone head-start window).
    pub(crate) fn cancel_pending_exit(&mut self) {
        self.attempt = Attempt::Ready;
        self.lid_was_open = false;
        self.confirm = None;
        self.deferred = None;
    }

    /// Record that the last preconnect attempt failed because Windows did not
    /// have the Bluetooth audio device ready yet (e.g. right after wake).
    pub(crate) fn mark_unavailable(&mut self) {
        if self.attempt == Attempt::Exit && !self.unavailable_retried {
            self.unavailable_pending = true;
        }
    }

    /// Clear any pending wake/bridge recovery retry (e.g. user pressed Disconnect).
    pub(crate) fn clear_unavailable(&mut self) {
        if self.deferred.take().is_some() {
            self.attempt = Attempt::Ready;
            self.lid_was_open = false;
            self.confirm = None;
        }
        self.unavailable_pending = false;
    }

    // A retry made during the page consumes the exit retry too.
    pub(crate) fn consume_retry(&mut self) {
        self.clear_unavailable();
        self.unavailable_retried = true;
        self.confirm = None;
        self.attempt = Attempt::Exit;
    }

    /// Called when the bridge service recovers to `running`. Consumes at most
    /// one pending unavailable-device retry; returns `true` when the caller
    /// should immediately issue one passive preconnect retry.
    pub(crate) fn recover_after_unavailable(&mut self, nearby: bool, eligible: bool) -> bool {
        if !self.unavailable_pending {
            return false;
        }
        self.unavailable_pending = false;
        if !eligible {
            return false;
        }
        self.consume_retry();
        if nearby {
            true
        } else {
            self.attempt = Attempt::Ready;
            false
        }
    }

    /// In-case preconnect is disabled so there is no separate early-lid retry
    /// state; retained for caller symmetry.
    pub(crate) fn failed(&mut self, _now: Instant) -> bool {
        false
    }

    pub(crate) fn observe(&mut self, now: Instant, advert: &ProximityData, eligible: bool) -> bool {
        if eligible
            && self
                .last_seen
                .is_some_and(|t| now.saturating_duration_since(t) > ABSENT_RESET)
        {
            *self = Self::default();
        }
        self.last_seen = Some(now);
        if self.model != Some(advert.model_id) {
            self.model = Some(advert.model_id);
            self.in_case_since = None;
            self.confirm = None;
            self.lid_was_open = false;
        }
        if !eligible {
            self.confirm = None;
            self.in_case_since = None;
            return false;
        }
        if advert.both_in_case {
            self.confirm = None;
            let since = *self.in_case_since.get_or_insert(now);
            if now.saturating_duration_since(since) >= IN_CASE_STABLE {
                self.attempt = Attempt::Ready;
                self.lid_was_open = false;
                self.unavailable_pending = false;
                self.unavailable_retried = false;
            }
            return false;
        }
        self.in_case_since = None;
        // Pro 1 often omits the case nibble once the buds leave the case.
        // With an open lid and a non-charging bud reporting its level, the
        // first out-of-case advertisement is enough. Never trigger while both
        // buds are still in the case.
        let out = reliable_exit(advert);
        let open_exit = advert.lid_open && out;
        let opening = open_exit && !self.lid_was_open;
        self.lid_was_open = advert.lid_open && (open_exit || self.lid_was_open);
        if opening && self.attempt == Attempt::Ready {
            self.attempt = Attempt::Exit;
            self.confirm = None;
            return true;
        }
        if !out || self.attempt != Attempt::Ready {
            self.confirm = None;
            return false;
        }
        if self
            .confirm
            .is_some_and(|t| now.saturating_duration_since(t) <= CONFIRM_WINDOW)
        {
            self.confirm = None;
            self.attempt = Attempt::Exit;
            true
        } else {
            self.confirm = Some(now);
            false
        }
    }
}

#[cfg(test)]
mod lid_tests;

fn reliable_exit(a: &ProximityData) -> bool {
    !a.both_in_case
        && ((a.left.is_some() && !a.left_charging) || (a.right.is_some() && !a.right_charging))
}

#[cfg(test)]
mod tests {
    use super::*;
    const M: u16 = 0x200E;
    fn at(t: Instant, ms: u64) -> Instant {
        t + Duration::from_millis(ms)
    }
    fn out(model: u16) -> ProximityData {
        ProximityData {
            model_id: model,
            left: Some(80),
            right: Some(70),
            ..Default::default()
        }
    }
    fn cased(model: u16) -> ProximityData {
        ProximityData {
            model_id: model,
            lid_open: true,
            both_in_case: true,
            left: Some(100),
            right: Some(100),
            left_charging: true,
            right_charging: true,
            ..Default::default()
        }
    }

    #[test]
    fn pro1_open_lid_without_case_level_does_not_wait_for_a_second_frame() {
        let now = Instant::now();
        let mut p = Preconnect::default();
        let mut a = out(M);
        a.lid_open = true;
        assert!(p.observe(now, &a, true));
        assert!(!p.observe(at(now, 1316), &a, true));
        assert!(!p.failed(at(now, 5500)));
        assert!(!p.observe(at(now, 6000), &a, true));
    }

    #[test]
    fn open_lid_without_case_level_requires_a_bud_out_and_not_charging() {
        let now = Instant::now();
        let mut p = Preconnect::default();
        let mut a = cased(M);
        a.both_in_case = false;
        assert!(!p.observe(now, &a, true));
        a.left_charging = false;
        assert!(p.observe(at(now, 50), &a, true));
    }

    #[test]
    fn confirms_two_frames_then_stays_quiet() {
        let (t, mut p) = (Instant::now(), Preconnect::default());
        assert!(!p.observe(at(t, 0), &out(M), true));
        assert!(p.observe(at(t, 400), &out(M), true));
        assert!((2..12).all(|i| !p.observe(at(t, i * 400), &out(M), true)));
    }
    #[test]
    fn single_frame_or_slow_pair_does_not_confirm() {
        let (t, mut p) = (Instant::now(), Preconnect::default());
        assert!(!p.observe(at(t, 0), &out(M), true));
        assert!(!p.observe(at(t, 2001), &out(M), true));
        assert!(!p.observe(at(t, 4002), &out(M), true));
    }
    #[test]
    fn lid_without_case_telemetry_does_not_trigger_while_cased() {
        let (t, mut p) = (Instant::now(), Preconnect::default());
        assert!((0..20).all(|i| !p.observe(at(t, i * 300), &cased(M), true)));
    }
    #[test]
    fn charging_or_missing_battery_is_not_an_exit() {
        let (t, mut p) = (Instant::now(), Preconnect::default());
        let mut a = out(M);
        a.left_charging = true;
        a.right = None;
        assert!((0..4).all(|i| !p.observe(at(t, i * 300), &a, true)));
        assert!(!p.observe(at(t, 2000), &out(M), true));
        assert!(p.observe(at(t, 2300), &out(M), true));
    }
    #[test]
    fn ineligible_does_not_accumulate_or_rearm() {
        let (t, mut p) = (Instant::now(), Preconnect::default());
        assert!(!p.observe(at(t, 0), &out(M), true));
        assert!(!p.observe(at(t, 300), &out(M), false));
        assert!(!p.observe(at(t, 600), &out(M), true));
        assert!(p.observe(at(t, 900), &out(M), true));
        assert!((1..20).all(|i| !p.observe(at(t, 900 + i * 200), &out(M), i % 2 == 0)));
    }
    #[test]
    fn stable_in_case_rearms_but_a_single_frame_does_not() {
        let (t, mut p) = (Instant::now(), Preconnect::default());
        assert!(!p.observe(at(t, 0), &out(M), true));
        assert!(p.observe(at(t, 300), &out(M), true));
        assert!(!p.observe(at(t, 1000), &cased(M), true));
        assert!(!p.observe(at(t, 1200), &out(M), true));
        assert!(!p.observe(at(t, 5000), &cased(M), true));
        assert!(!p.observe(at(t, 8000), &cased(M), true));
        assert!(!p.observe(at(t, 9000), &out(M), true));
        assert!(p.observe(at(t, 9300), &out(M), true));
    }
    #[test]
    fn long_absence_starts_a_new_visit() {
        let (t, mut p) = (Instant::now(), Preconnect::default());
        assert!(!p.observe(at(t, 0), &out(M), true));
        assert!(p.observe(at(t, 300), &out(M), true));
        assert!(!p.observe(at(t, 30_000), &out(M), true));
        assert!(!p.observe(at(t, 80_000), &out(M), true));
        assert!(p.observe(at(t, 80_300), &out(M), true));
    }
    #[test]
    fn interleaved_models_do_not_confirm_each_other() {
        let (t, mut p) = (Instant::now(), Preconnect::default());
        assert!(!p.observe(at(t, 0), &out(M), true));
        assert!(!p.observe(at(t, 200), &out(0x2013), true));
        assert!(!p.observe(at(t, 400), &out(M), true));
        assert!(p.observe(at(t, 600), &out(M), true));
        assert!(!p.observe(at(t, 800), &out(0x2013), true));
        assert!(!p.observe(at(t, 1000), &out(M), true));
    }
}

#[cfg(test)]
mod pending_tests {
    use super::*;

    #[test]
    fn issue01_deferred_lid_is_fresh_confirmed_and_consumed_once() {
        let t = Instant::now();
        let open = ProximityData {
            lid_open: true,
            left: Some(80),
            model_id: 0x200e,
            ..Default::default()
        };
        let mut p = Preconnect::default();
        assert!(!p.observe_for_bridge(t, &open, true, true));
        assert!(p.take_deferred(t, true));
        assert!(!p.take_deferred(t, true));
        for cancel in 0..4 {
            let mut p = Preconnect::default();
            assert!(!p.observe_for_bridge(t, &open, true, true));
            match cancel {
                0 => p.clear_unavailable(),
                1 => {
                    assert!(!p.take_deferred(t, false));
                }
                2 => {
                    assert!(!p.take_deferred(t + Duration::from_secs(31), true));
                }
                _ => {
                    let closed = ProximityData {
                        model_id: 0x200e,
                        both_in_case: true,
                        ..Default::default()
                    };
                    assert!(!p.observe_for_bridge(t, &closed, true, true));
                }
            }
            assert!(!p.take_deferred(t, true));
        }
        let mut p = Preconnect::default();
        let tentative = ProximityData {
            lid_open: true,
            ..Default::default()
        };
        assert!(!p.observe_for_bridge(t, &tentative, true, true));
        assert!(!p.take_deferred(t, true));
    }

    #[test]
    fn in_case_open_lid_defers_until_real_exit_and_defer_at_recovers() {
        let t = Instant::now();
        let mut p = Preconnect::default();
        let mut a = ProximityData {
            model_id: 0x200e,
            left: Some(100),
            case: Some(60),
            both_in_case: true,
            lid_open: true,
            left_charging: true,
            ..Default::default()
        };
        // Lid open while both buds are still in case must never trigger.
        assert!(!p.observe(t, &a, true));
        // Real case-exit fires once.
        a.left_charging = false;
        a.both_in_case = false;
        let exit_at = t + Duration::from_secs(2);
        assert!(p.observe(exit_at, &a, true));
        assert!(!p.failed(t + Duration::from_millis(5500)));
        // If bridge drops during the phone head-start window, defer_at preserves the timestamp.
        p.defer_at(exit_at);
        assert_eq!(p.take_deferred_at(exit_at + Duration::from_millis(800), true), Some(exit_at));
        assert_eq!(p.take_deferred_at(exit_at + Duration::from_millis(900), true), None);
        // Repeated out-of-case adverts do not refire.
        assert!(!p.observe(t + Duration::from_secs(12), &a, true));

        // Returning to case while bridge-deferred clears the deferred trigger even with lid open.
        let mut p2 = Preconnect::default();
        assert!(!p2.observe_for_bridge(exit_at, &a, true, true));
        let open_in_case = ProximityData {
            model_id: 0x200e,
            left: Some(100),
            case: Some(60),
            both_in_case: true,
            lid_open: true,
            ..Default::default()
        };
        assert!(!p2.observe_for_bridge(exit_at + Duration::from_millis(500), &open_in_case, true, true));
        assert_eq!(p2.take_deferred_at(exit_at + Duration::from_secs(1), true), None);
        // Taking a bud back out once bridge is running triggers cleanly.
        assert!(p2.observe_for_bridge(exit_at + Duration::from_secs(2), &a, true, false));
    }

    #[test]
    fn unavailable_device_then_bridge_recovery_retries_once_when_eligible() {
        let t = Instant::now();
        let mut p = Preconnect::default();
        let mut a = ProximityData {
            model_id: 0x200e,
            left: Some(90),
            right: Some(90),
            both_in_case: false,
            lid_open: true,
            ..Default::default()
        };
        // Initial preconnect right after wake fails because BT audio device isn't ready yet.
        assert!(p.observe(t, &a, true));
        p.mark_unavailable();
        assert!(!p.failed(t + Duration::from_millis(5500)));
        // Bridge recovers while buds are nearby and eligible -> retry exactly once.
        assert!(p.recover_after_unavailable(true, true));
        // Second recovery / repeated adverts must NOT loop.
        p.mark_unavailable();
        assert!(!p.recover_after_unavailable(true, true));
        a.lid_open = false;
        assert!(!p.observe(t + Duration::from_secs(7), &a, true));
    }

    #[test]
    fn unavailable_recovery_respects_manual_disconnect_or_ineligible() {
        let t = Instant::now();
        let mut p = Preconnect::default();
        let a = ProximityData {
            model_id: 0x200e,
            left: Some(90),
            both_in_case: false,
            lid_open: true,
            ..Default::default()
        };
        assert!(p.observe(t, &a, true));
        p.mark_unavailable();
        // User disabled auto-switch or already connected -> must NOT retry.
        assert!(!p.recover_after_unavailable(true, false));

        // Explicit manual disconnect clears any pending recovery.
        let mut p2 = Preconnect::default();
        assert!(p2.observe(t, &a, true));
        p2.mark_unavailable();
        p2.clear_unavailable();
        assert!(!p2.recover_after_unavailable(true, true));
    }
}
