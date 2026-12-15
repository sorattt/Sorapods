//! Latency regression tests for the 120 ms smart-routing sampler.
//!
//! These drive only the public `Session` surface (`hosts`, `source`, `tick`),
//! so no `Driver`, radio, clock, or platform service is needed. The daemon
//! calls `tick` once per `PLAYBACK_POLL` (120 ms), so every scenario advances
//! time by that interval unless it names an explicit deadline.

use super::*;
use std::time::{Duration, Instant};
use Action::*;

/// One playback-watcher sample.
const SAMPLE: Duration = Duration::from_millis(120);

/// Local PC radio address used by the synthetic 0x2E tables.
const PC: u64 = 0x0102_0304_0506;

/// 0x2E table captured while this PC was still streaming.
///
/// Entry 0 is the local radio (`01 02 03 04 05 06`) with flags `[02, 02]`; the
/// second byte has bit 1 set, so the session records `local_plays = true`.
/// Entry 1 is the phone (`07 08 09 0a 0b 0c`) with flags `[02, 00]`. Both first
/// bytes are `02`, so the table represents a confirmed dual-host connection.
const STALE_LOCAL_PLAYING: [u8; 25] = [
    4, 0, 4, 0, 0x2e, 0, 1, 0, 2, //
    1, 2, 3, 4, 5, 6, 2, 2, //
    7, 8, 9, 10, 11, 12, 2, 0,
];

/// 0x0E source report from the phone: media (`02`), not a call.
const PHONE_MEDIA: [u8; 13] = [4, 0, 4, 0, 0x0e, 0, 12, 11, 10, 9, 8, 7, 2];

/// 0x0E source report from the phone: call (`01`).
const PHONE_CALL: [u8; 13] = [4, 0, 4, 0, 0x0e, 0, 12, 11, 10, 9, 8, 7, 1];

/// 0x0E source report meaning no host currently provides audio.
const IDLE: [u8; 13] = [4, 0, 4, 0, 0x0e, 0, 0, 0, 0, 0, 0, 0, 0];

/// Build a confirmed dual-host session from the stale 0x2E snapshot.
fn dual_host_session(t: Instant) -> Session {
    let mut s = Session::default();
    assert!(
        s.hosts(&STALE_LOCAL_PLAYING, &[PC], t).is_some(),
        "a both-02 host table must publish the initial priority list"
    );
    assert!(s.has_peer(), "the table must establish the peer pair");
    s
}

/// Scenario 1 — local idle plus a stale 0x2E that still claims this PC plays.
///
/// Three silent 120 ms samples re-arm the switch. The first two audible
/// samples must then emit exactly one Claim, and uninterrupted playback must
/// not repeat it.
#[test]
fn stale_local_play_flag_still_claims_within_two_samples() {
    let t = Instant::now();
    let mut s = dual_host_session(t);

    // The buds report no active source; only the old table still says the PC
    // is playing (local_plays == true).
    s.source(&IDLE, t + SAMPLE);

    let mut now = t + 2 * SAMPLE;
    for _ in 0..3 {
        assert_eq!(
            s.tick(now, false, false, false, true),
            Wait,
            "a silent sample only re-arms; it must not act"
        );
        now += SAMPLE;
    }

    // First audible sample: still waiting for the second confirmation.
    assert_eq!(s.tick(now, true, true, false, true), Wait);
    now += SAMPLE;
    // Second audible sample: the Claim must go out now (within two samples).
    assert_eq!(s.tick(now, true, true, false, true), Claim);

    // The same uninterrupted playback must never claim a second time.
    for _ in 0..25 {
        now += SAMPLE;
        assert_eq!(
            s.tick(now, true, true, false, true),
            Wait,
            "a Claim is a rising-edge event, not a per-sample one"
        );
    }
}

/// Scenario 2 — the phone takes the stream while the local player still plays.
///
/// Nothing pauses at 100 ms; by 400 ms the exact handoff player key must have
/// been paused once, and continued playback must not pause it again.
#[test]
fn phone_takeover_pauses_between_100ms_and_400ms_once() {
    let t = Instant::now();
    let mut s = dual_host_session(t);

    // The local player is audible right up to the takeover.
    assert_eq!(s.tick(t, true, true, false, true), Wait);
    s.source(&PHONE_MEDIA, t);

    let at_100 = s.tick(t + Duration::from_millis(100), true, true, false, true);
    assert!(
        !matches!(at_100, Pause(_)),
        "100 ms is inside the grace window, got {at_100:?}"
    );

    let at_400 = s.tick(t + Duration::from_millis(400), true, true, false, true);
    assert!(
        matches!(at_400, Pause(key) if key == t),
        "expected Pause(takeover) by 400 ms, got {at_400:?}"
    );

    let mut now = t + Duration::from_millis(400);
    for _ in 0..25 {
        now += SAMPLE;
        assert!(
            !matches!(s.tick(now, true, true, false, true), Pause(_)),
            "the same handoff must pause only once"
        );
    }
}

/// Scenario 3 — a fresh local playback while the buds report a phone call.
///
/// The switch is armed by ordinary silence, and two audible samples would
/// normally Claim, but the call state must suppress it for the whole playback.
#[test]
fn local_play_during_phone_call_never_claims() {
    let t = Instant::now();
    let mut s = dual_host_session(t);
    s.source(&PHONE_CALL, t);

    // Silence between songs re-arms the switch.
    let mut now = t;
    for _ in 0..3 {
        now += SAMPLE;
        assert_eq!(s.tick(now, false, false, false, true), Wait);
    }

    // A new local player starts; it must not get a Claim during a call.
    for _ in 0..2 {
        now += SAMPLE;
        let a = s.tick(now, true, true, false, true);
        assert!(
            !matches!(a, Claim),
            "a phone call must suppress Claim, got {a:?}"
        );
    }
    for _ in 0..25 {
        now += SAMPLE;
        let a = s.tick(now, true, true, false, true);
        assert!(!matches!(a, Claim), "call protection must hold, got {a:?}");
    }
}

/// Scenario 4 — a long handoff pause must not drop the dual-host pair.
///
/// After the local player is paused for the phone, ten minutes of remote
/// playback must keep the pair, the confirmed source, and the paused player
/// key intact.
#[test]
fn long_pause_keeps_dual_host_pair() {
    let t = Instant::now();
    let mut s = dual_host_session(t);
    s.source(&PHONE_MEDIA, t);

    // Drive the handoff until it pauses the local player.
    let mut now = t;
    let mut paused = false;
    for _ in 0..30 {
        now += SAMPLE;
        if matches!(s.tick(now, true, true, false, true), Pause(_)) {
            paused = true;
            break;
        }
    }
    assert!(paused, "the handoff must pause the local player");

    // Ten minutes of phone playback while this PC stays silent.
    for _ in 0..5_000 {
        now += SAMPLE;
        assert_eq!(s.tick(now, false, false, false, true), Wait);
    }
    assert!(s.has_peer(), "the shared link must survive a long pause");
    assert!(s.remote(), "the phone must still own the source");
    assert!(
        s.holds_player(t),
        "the paused player key must still be held"
    );
    assert!(
        s.hosts(&STALE_LOCAL_PLAYING, &[PC], now + SAMPLE).is_some(),
        "the same two-host table must still be accepted"
    );
    assert!(s.has_peer());
}
