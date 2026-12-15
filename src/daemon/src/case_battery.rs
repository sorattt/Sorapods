//! Prefer case reports from our paired AAP session. BLE is coarser, and
//! proximity packets by themselves cannot prove which pair sent them.
use crate::{aap, le};
use sorapods_ipc::{Battery, CaseSource};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const DIRECT_TTL: u64 = 120;
const BLE_TTL: u64 = 30;

/// The first case packet after insertion can say 0% for a second. Keep
/// publishing bud updates, but delay that single field and its warning.
#[derive(Default)]
pub struct ZeroGuard(Option<(Instant, bool)>);

impl ZeroGuard {
    pub fn filter(&mut self, b: &mut aap::Battery, now: Instant) {
        if !b.case_reported {
            return;
        }
        if b.case == Some(0) {
            self.0.get_or_insert((now, b.case_charging)).1 = b.case_charging;
            b.case_reported = false;
            b.case = None;
            b.case_charging = false;
        } else {
            self.0 = None;
        }
    }

    pub fn ready(&mut self, now: Instant) -> Option<aap::Battery> {
        let (start, charging) = self.0?;
        if now.saturating_duration_since(start) < Duration::from_secs(2) {
            return None;
        }
        self.0 = None;
        Some(aap::Battery {
            case_reported: true,
            case: Some(0),
            case_charging: charging,
            ..Default::default()
        })
    }
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[derive(Default)]
pub struct Meter {
    saved: Option<(u8, Option<u64>)>,
    candidate: Option<(u16, u8, bool, u64)>,
}

impl Meter {
    pub fn new(level: Option<u8>, at: Option<u64>) -> Self {
        Self {
            saved: level.map(|v| (v, at)),
            candidate: None,
        }
    }

    pub fn restore(&self, b: &mut Battery) {
        b.case_charging = false;
        b.case = self.saved.map(|v| v.0);
        b.case_updated_at = self.saved.and_then(|v| v.1);
        b.case_source = if b.case.is_some() {
            CaseSource::Cached
        } else {
            CaseSource::Unknown
        };
    }

    pub fn expire(&self, b: &mut Battery, connected: bool, now: u64) -> bool {
        let age = b
            .case_updated_at
            .and_then(|at| now.checked_sub(at))
            .unwrap_or(u64::MAX);
        match b.case_source {
            CaseSource::Aap if !connected || age >= DIRECT_TTL => self.restore(b),
            CaseSource::Ble if age >= BLE_TTL => self.restore(b),
            _ => return false,
        }
        true
    }

    pub fn direct(&mut self, b: &mut Battery, packet: &aap::Battery, now: u64) {
        if !packet.case_reported {
            return;
        }
        self.candidate = None;
        if let Some(v) = packet.case {
            self.saved = Some((v, Some(now)));
            b.case = Some(v);
            b.case_charging = packet.case_charging;
            b.case_source = CaseSource::Aap;
            b.case_updated_at = Some(now);
        } else if matches!(b.case_source, CaseSource::Aap | CaseSource::Ble) {
            // Issue 07: an explicit unavailable case report (case_reported=true,
            // case=None) must immediately clear a stale BLE estimate and its
            // charging flag too, falling back to Cached or Unknown.
            self.restore(b);
        }
    }

    // Require two consistent adverts. Do not replace a just-received 1% value
    // with a rounded 10% reading when the case has just gone out of range.
    pub fn nearby(&mut self, b: &mut Battery, a: &le::ProximityData, now: u64) -> bool {
        let Some(v) = a.case else {
            self.candidate = None;
            return false;
        };
        let prev = self
            .candidate
            .replace((a.model_id, v, a.case_charging, now));
        if !prev.is_some_and(|(m, p, c, t)| {
            m == a.model_id
                && p == v
                && c == a.case_charging
                && now.checked_sub(t).is_some_and(|d| d <= 2)
        }) {
            return false;
        }
        if b.case_source == CaseSource::Aap
            || self.saved.is_some_and(|(_, at)| {
                at.and_then(|t| now.checked_sub(t))
                    .is_some_and(|age| age < 15)
            })
        {
            return false;
        }
        let changed = b.case_source != CaseSource::Ble
            || b.case != Some(v)
            || b.case_charging != a.case_charging;
        b.case_source = CaseSource::Ble;
        b.case = Some(v);
        b.case_charging = a.case_charging;
        b.case_updated_at = Some(now);
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn packet(level: u8, status: u8) -> aap::Battery {
        aap::parse_battery(&[4, 0, 4, 0, 4, 0, 1, 8, 0, level, status, 0]).unwrap()
    }

    #[test]
    fn insertion_trace_replaces_zero_before_display_and_low_warning() {
        let start = Instant::now();
        let mut guard = ZeroGuard::default();
        let mut first = packet(0, 0);
        first.left = Some(100);
        guard.filter(&mut first, start);
        assert_eq!((first.case, first.left), (None, Some(100)));
        let mut next = packet(64, 1);
        guard.filter(&mut next, start + Duration::from_millis(1112));
        assert_eq!((next.case, next.case_charging), (Some(64), true));
        assert!(guard.ready(start + Duration::from_secs(3)).is_none());
    }

    #[test]
    fn legitimate_zero_survives_partial_updates_and_repeated_zeroes() {
        let start = Instant::now();
        let mut guard = ZeroGuard::default();
        guard.filter(&mut packet(0, 0), start);
        guard.filter(&mut packet(0, 1), start + Duration::from_secs(1));
        guard.filter(&mut aap::Battery::default(), start + Duration::from_secs(1));
        assert!(guard.ready(start + Duration::from_millis(1999)).is_none());
        let zero = guard.ready(start + Duration::from_secs(2)).unwrap();
        assert_eq!((zero.case, zero.case_charging), (Some(0), true));
        assert!(guard.ready(start + Duration::from_secs(4)).is_none());
    }

    #[test]
    fn direct_report_replaces_cache_even_at_same_level_and_refreshes_timestamp() {
        let mut m = Meter::new(Some(49), None);
        let mut b = Battery::default();
        m.restore(&mut b);
        assert_eq!(b.case_source, CaseSource::Cached);
        assert!(!b.case_charging);
        m.direct(&mut b, &packet(49, 1), 100);
        m.direct(&mut b, &packet(49, 1), 110);
        m.direct(&mut b, &aap::Battery::default(), 120);
        assert_eq!(b.case_updated_at, Some(110));
        assert_eq!(b.case_source, CaseSource::Aap);
        assert!(b.case_charging);
        assert!(!m.expire(&mut b, true, 229));
        assert!(m.expire(&mut b, true, 230));
        assert_eq!(b.case_source, CaseSource::Cached);
        assert!(!b.case_charging);
    }

    #[test]
    fn absent_invalid_and_disconnect_clear_charging_without_destroying_last_level() {
        for (level, status) in [(255, 1), (101, 5), (88, 4)] {
            let mut m = Meter::default();
            let mut b = Battery::default();
            m.direct(&mut b, &packet(0, 5), 10);
            assert!(b.case_charging);
            m.direct(&mut b, &packet(level, status), 12);
            assert_eq!(
                (b.case, b.case_charging, b.case_source),
                (Some(0), false, CaseSource::Cached)
            );
            m.direct(&mut b, &packet(100, 1), 13);
            assert!(m.expire(&mut b, false, 14));
            assert_eq!(b.case, Some(100));
            assert!(!b.case_charging);
        }
    }

    #[test]
    fn broadcast_is_confirmed_updateable_and_never_persisted() {
        let mut m = Meter::new(Some(49), Some(10));
        let mut b = Battery::default();
        m.restore(&mut b);
        let mut a = le::ProximityData {
            case: Some(60),
            ..Default::default()
        };
        assert!(!m.nearby(&mut b, &a, 30));
        assert!(m.nearby(&mut b, &a, 31));
        a.case = Some(70);
        assert!(!m.nearby(&mut b, &a, 32));
        assert!(m.nearby(&mut b, &a, 33));
        assert_eq!(b.case, Some(70));
        assert!(m.expire(&mut b, false, 63));
        assert_eq!(b.case, Some(49));
        m.direct(&mut b, &packet(71, 1), 64);
        assert!(!m.nearby(&mut b, &a, 65));
        assert!(!m.nearby(&mut b, &a, 66));
        assert_eq!(b.case, Some(71));
    }

    #[test]
    fn issue07_explicit_unavailable_clears_ble_estimate_and_charging_immediately() {
        // Case A: cached direct history exists -> BLE estimate replaced by Cached (no charging).
        let mut m = Meter::new(Some(49), Some(10));
        let mut b = Battery::default();
        m.restore(&mut b);
        let a = le::ProximityData {
            case: Some(70),
            case_charging: true,
            ..Default::default()
        };
        assert!(!m.nearby(&mut b, &a, 30));
        assert!(m.nearby(&mut b, &a, 31));
        assert_eq!((b.case, b.case_charging, b.case_source), (Some(70), true, CaseSource::Ble));

        // Normal packet omitting case field (case_reported=false) must NOT clear BLE estimate.
        m.direct(&mut b, &aap::Battery::default(), 32);
        assert_eq!((b.case, b.case_charging, b.case_source), (Some(70), true, CaseSource::Ble));

        // Explicit unavailable case report (level=255 or status=4) clears BLE estimate immediately.
        m.direct(&mut b, &packet(255, 1), 33);
        assert_eq!((b.case, b.case_charging, b.case_source), (Some(49), false, CaseSource::Cached));

        // Case B: no cached history -> cleared to Unknown / None / charging=false.
        let mut m2 = Meter::default();
        let mut b2 = Battery::default();
        assert!(!m2.nearby(&mut b2, &a, 30));
        assert!(m2.nearby(&mut b2, &a, 31));
        assert_eq!((b2.case, b2.case_charging, b2.case_source), (Some(70), true, CaseSource::Ble));
        m2.direct(&mut b2, &packet(88, 4), 32);
        assert_eq!((b2.case, b2.case_charging, b2.case_source), (None, false, CaseSource::Unknown));
    }
}
