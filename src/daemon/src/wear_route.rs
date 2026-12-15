//! Pure-Rust wear routing: is the pair back in the case, or has a bud been taken
//! out? Two hints feed this, in different frames: [`WearRoute::ears`] (0x06
//! ear-detection packet) and [`WearRoute::charging`] (per-bud charging bits).
//! Only a *positive* signal confirms anything: both sides `InCase`, or both sides
//! charging in one frame with neither reported worn, means in-case; a definite `InEar`/`OutOfEar`
//! means at least one bud is out. A single bud's charging bit dropping (battery
//! full) is not a removal, and `Transitional`/`Disconnected` are in-motion/off-link
//! values that must not fake one. Everything else holds the previous state.
//! `Some(true)` = both in the case, `Some(false)` = at least one out, `None` =
//! unchanged or not reliable enough to decide.

use crate::aap::EarStatus;

#[derive(Default)]
pub(crate) struct WearRoute {
    /// `Some(true)` both in case, `Some(false)` at least one out, `None` unknown.
    state: Option<bool>,
    wearing: bool,
}

impl WearRoute {
    /// Record a decided state, reporting it only when it actually changed.
    fn settle(&mut self, in_case: bool) -> Option<bool> {
        if self.state == Some(in_case) {
            return None;
        }
        self.state = Some(in_case);
        Some(in_case)
    }

    /// Ear-detection frame: both `InCase` confirms in-case; one definite
    /// `InEar`/`OutOfEar` confirms a bud is out (the other side then cannot be
    /// "both in case"). `Transitional`/`Disconnected` carry no verdict, so a lone
    /// `InCase` next to them is never read as a removal.
    pub(crate) fn ears(&mut self, pair: [EarStatus; 2]) -> Option<bool> {
        // Issue 05: only update `wearing` from conclusive readings. A
        // Transitional/Unknown frame must NOT clear `wearing = true`, or a
        // subsequent stale both-charging battery frame would falsely flip the
        // state to "both in case".
        if pair.contains(&EarStatus::InEar) {
            self.wearing = true;
        } else if !pair.iter().any(|s| s.is_transitional()) {
            self.wearing = false;
        }
        if pair
            .iter()
            .any(|s| matches!(s, EarStatus::InEar | EarStatus::OutOfEar))
        {
            return self.settle(false);
        }
        if pair.iter().all(|s| *s == EarStatus::InCase) {
            return self.settle(true);
        }
        None
    }

    /// Battery frame: only both sides charging in the same frame means "back in
    /// the case". One side stopping (full battery, lid over one bud, missing
    /// sample) is never a removal.
    pub(crate) fn charging(&mut self, left: Option<bool>, right: Option<bool>) -> Option<bool> {
        // REQUEST_NOTIFS can replay both charging flags from the open case
        // while one ear is still worn. Trust the current ear report first.
        if !self.wearing && left == Some(true) && right == Some(true) {
            return self.settle(true);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use EarStatus::*;

    #[test]
    fn removal_then_return_reports_only_changes() {
        let mut w = WearRoute::default();
        assert_eq!(w.ears([InEar, InCase]), Some(false), "first out reported");
        assert_eq!(w.ears([InEar, InCase]), None);
        assert_eq!(
            w.ears([InCase, OutOfEar]),
            None,
            "same out state, no repeat"
        );
        assert_eq!(w.ears([InCase, InCase]), Some(true));
        assert_eq!(w.ears([InCase, InCase]), None);
        assert_eq!(w.ears([InCase, InEar]), Some(false));
        assert_eq!(w.ears([InEar, OutOfEar]), None);
        assert_eq!(w.ears([InCase, InCase]), Some(true));
    }

    #[test]
    fn transitional_and_disconnected_never_fake_a_removal() {
        let mut w = WearRoute::default();
        assert_eq!(w.ears([InCase, InCase]), Some(true));
        assert_eq!(w.ears([InCase, Transitional]), None);
        assert_eq!(w.ears([Disconnected, InCase]), None);
        assert_eq!(w.ears([Transitional, Transitional]), None);
        assert_eq!(w.ears([InCase, InCase]), None, "still in the case");
    }

    #[test]
    fn charging_needs_both_sides_in_the_same_frame() {
        let mut w = WearRoute::default();
        assert_eq!(w.charging(Some(true), Some(true)), Some(true));
        assert_eq!(w.charging(Some(true), Some(true)), None);
        assert_eq!(w.charging(Some(true), Some(false)), None);
        assert_eq!(w.charging(Some(false), Some(true)), None);
        assert_eq!(w.charging(Some(false), Some(false)), None);
        assert_eq!(w.charging(None, None), None);
    }

    #[test]
    fn single_side_charging_stop_is_not_a_removal() {
        let mut w = WearRoute::default();
        assert_eq!(w.charging(Some(true), Some(true)), Some(true));
        assert_eq!(w.charging(Some(true), Some(false)), None);
        assert_eq!(w.charging(Some(false), Some(false)), None);
        assert_eq!(w.ears([InCase, InCase]), None, "state kept: in case");
        assert_eq!(w.ears([InEar, InCase]), Some(false));
    }

    #[test]
    fn charging_confirms_return_and_missing_samples_are_inconclusive() {
        let mut w = WearRoute::default();
        assert_eq!(w.ears([InEar, OutOfEar]), Some(false));
        assert_eq!(w.charging(Some(true), Some(true)), None);
        assert_eq!(w.ears([OutOfEar, Disconnected]), None);
        assert_eq!(
            w.charging(Some(true), Some(true)),
            Some(true),
            "back in case"
        );
        assert_eq!(w.ears([InCase, InCase]), None);
        assert_eq!(w.charging(None, Some(true)), None);
        assert_eq!(w.ears([Transitional, Disconnected]), None);
        assert_eq!(w.ears([InCase, Transitional]), None);
        assert_eq!(w.ears([InCase, Disconnected]), None);
        assert_eq!(
            w.ears([InEar, Disconnected]),
            Some(false),
            "one side enough"
        );
    }

    #[test]
    fn charging_replay_cannot_eject_an_in_ear_bud() {
        let mut w = WearRoute::default();
        assert_eq!(w.ears([InCase, InEar]), Some(false));
        assert_eq!(w.charging(Some(true), Some(true)), None);
        assert_eq!(w.ears([InCase, InEar]), None);
        assert_eq!(w.ears([OutOfEar, InCase]), None);
        assert_eq!(w.ears([InCase, InCase]), Some(true));
    }

    #[test]
    fn jitter_emits_only_real_changes() {
        let mut w = WearRoute::default();
        assert_eq!(w.ears([InCase, Transitional]), None);
        assert_eq!(w.ears([Transitional, InCase]), None);
        assert_eq!(w.ears([InCase, InCase]), Some(true));
        for _ in 0..3 {
            assert_eq!(w.ears([InCase, Transitional]), None);
            assert_eq!(w.ears([InCase, InCase]), None);
        }
        assert_eq!(w.ears([InCase, InEar]), Some(false));
        assert_eq!(w.ears([InCase, Transitional]), None);
        assert_eq!(w.ears([OutOfEar, InCase]), None);
        assert_eq!(w.ears([InCase, InCase]), Some(true));
    }

    #[test]
    fn issue05_transitional_or_unknown_preserves_wearing_and_never_fakes_removal() {
        // One bud worn -> transitional / unknown -> stale both-charging replay must NOT mark in-case.
        let mut w = WearRoute::default();
        assert_eq!(w.ears([InEar, InCase]), Some(false));
        assert_eq!(w.ears([Transitional, InCase]), None);
        assert_eq!(w.charging(Some(true), Some(true)), None);
        assert_eq!(w.ears([Unknown, InCase]), None);
        assert_eq!(w.charging(Some(true), Some(true)), None);

        // Both buds in case -> Unknown byte must NOT fake a bud removal.
        let mut w2 = WearRoute::default();
        assert_eq!(w2.ears([InCase, InCase]), Some(true));
        assert_eq!(w2.ears([Unknown, InCase]), None);
        assert_eq!(w2.ears([Unknown, Unknown]), None);
    }
}
