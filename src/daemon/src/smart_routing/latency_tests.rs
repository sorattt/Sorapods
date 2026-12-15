//! Latency regression tests for the 120 ms smart-routing sampler.
//!
//! These drive the `Session` surface (`hosts`, `source`, `tick`, `priority`),
//! so no `Driver`, radio, clock, or platform service is needed. A few 0x2E
//! checks also read internal flags (`armed`, `both_connected`, `last_list`)
//! to pin down when the early phone handoff is allowed. The daemon calls
//! `tick` once per `PLAYBACK_POLL` (120 ms), so every scenario advances time
//! by that interval unless it names an explicit deadline.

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

/// 0x0E source report from this PC: media (`02`), so `Source::Local`.
const PC_MEDIA: [u8; 13] = [4, 0, 4, 0, 0x0e, 0, 6, 5, 4, 3, 2, 1, 2];

/// Peer radio address used by the synthetic 0x2E tables (`07 08 09 0a 0b 0c`).
const PHONE: u64 = 0x0708_090a_0b0c;

/// Build a raw `0x2E` host table from `(address, status, flags)` entries.
///
/// Addresses are written in the big-endian order the buds use, so
/// `(PC, 2, 0x07)` is the captured `01 02 03 04 05 06 02 07` entry. A status of
/// `02` on both entries is what the session accepts as a dual-host connection;
/// bit 1 of the second flags byte is `HOST_PLAYS`.
fn host_table(entries: &[(u64, u8, u8)]) -> Vec<u8> {
    let mut data = vec![4, 0, 4, 0, 0x2e, 0, 1, 0, entries.len() as u8];
    for &(addr, status, flags) in entries {
        data.extend_from_slice(&addr.to_be_bytes()[2..]);
        data.push(status);
        data.push(flags);
    }
    data
}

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

/// Scenario 5 — the 0x2E table flips HOST_PLAYS to the phone while the PC is
/// still streaming, as captured at 09:31–09:32 (`PC=[02 07], phone=[02 01]`
/// followed by `phone=[02 03], PC=[02 05]`).
///
/// The phone-first 0x14 list must go out the moment the table flips, and the
/// following `Idle` plus the ~1.1 s-later `Remote` must not repeat it. A game
/// that keeps playing must neither claim the stream back during that
/// transition nor pause the local player before the phone is confirmed.
#[test]
fn early_phone_priority_fires_on_host_table_flip_without_duplicate_on_remote() {
    let t = Instant::now();
    let at = |ms: u64| t + Duration::from_millis(ms);

    let mut s = Session::default();
    assert!(
        s.hosts(&host_table(&[(PC, 2, 0x07), (PHONE, 2, 0x01)]), &[PC], t)
            .is_some(),
        "the PC-owned 02/02 table must publish the initial PC-first list"
    );

    // Three silent samples arm the switch, then the game starts.
    for i in 1..=3 {
        assert_eq!(s.tick(at(120 * i), false, false, false, true), Wait);
    }
    assert!(s.armed, "silence re-arms the switch");
    s.source(&PC_MEDIA, at(360));
    assert_eq!(s.tick(at(480), true, true, false, true), Wait);
    assert!(s.armed, "one audible sample must not disarm on its own");

    // 09:32 — the buds hand HOST_PLAYS to the phone mid-stream.
    let list = s
        .hosts(
            &host_table(&[(PHONE, 2, 0x03), (PC, 2, 0x05)]),
            &[PC],
            at(600),
        )
        .expect("the flip must publish the phone-first list immediately");
    assert_eq!(&list[..7], &[4, 0, 4, 0, 0x14, 0, 2]);
    assert_eq!(
        &list[7..13],
        &[12, 11, 10, 9, 8, 7],
        "the phone must lead the priority list"
    );
    assert_eq!(
        &list[13..19],
        &[6, 5, 4, 3, 2, 1],
        "the PC must stay listed second"
    );
    assert!(s.both_connected, "both hosts must stay 02-connected");
    assert!(
        !s.armed,
        "a PC that is still audible must be disarmed during the transition"
    );

    // The handoff shows its usual Idle gap before the phone confirms.
    s.source(&IDLE, at(720));
    assert!(
        s.priority(at(720), true).is_none(),
        "an Idle report must not resend the phone-first list"
    );
    for i in 1..=3 {
        let a = s.tick(at(720 + 120 * i), true, true, false, true);
        assert!(
            matches!(a, Wait),
            "the ongoing game must neither claim nor pause during the transition, got {a:?}"
        );
    }

    // ~1.1 s after the flip the phone confirms with 0x0E Remote.
    let remote_at = at(1700);
    s.source(&PHONE_MEDIA, remote_at);
    assert!(s.remote());
    assert!(
        s.priority(remote_at, true).is_none(),
        "the confirmed Remote must not resend the list"
    );
    assert!(s.has_peer() && s.both_connected, "the pair must survive");
    // Only the confirmed Remote may pause the local player.
    assert_eq!(
        s.tick(remote_at + Duration::from_millis(400), true, true, false, true),
        Pause(remote_at)
    );
}

/// Scenario 6 — the PC player is already paused and the buds report `Idle`
/// while the PC-first list is still in effect. The same flag flip must still
/// advance the phone without waiting for a `Remote` report.
#[test]
fn early_phone_priority_also_fires_from_idle_after_pc_owned() {
    let t = Instant::now();
    let at = |ms: u64| t + Duration::from_millis(ms);

    let mut s = Session::default();
    assert!(
        s.hosts(&host_table(&[(PC, 2, 0x07), (PHONE, 2, 0x01)]), &[PC], t)
            .is_some()
    );
    s.source(&PC_MEDIA, at(120));
    assert_eq!(s.tick(at(240), true, true, false, true), Wait);
    assert_eq!(s.tick(at(360), true, true, false, true), Wait);

    // The local player is paused, so the buds report Idle.
    s.source(&IDLE, at(480));
    assert_eq!(s.last_list.unwrap().0, [PC, PHONE]);
    for i in 1..=3 {
        assert_eq!(s.tick(at(480 + 120 * i), false, false, false, true), Wait);
    }

    let list = s
        .hosts(
            &host_table(&[(PHONE, 2, 0x03), (PC, 2, 0x05)]),
            &[PC],
            at(1000),
        )
        .expect("a flip from Idle must still publish the phone-first list");
    assert_eq!(&list[7..13], &[12, 11, 10, 9, 8, 7]);
    assert_eq!(&list[13..19], &[6, 5, 4, 3, 2, 1]);
    assert!(s.peer_handoff, "the flip must be recorded as a peer handoff");
}

/// Scenario 7 — the list merely reorders (the phone moves to the top) while
/// the PC still owns HOST_PLAYS (`PC=[02 07]`, `phone=[02 01]`). A pure
/// reorder must never switch the priority to the phone.
#[test]
fn idle_list_reorder_without_peer_play_flag_keeps_pc_first() {
    let t = Instant::now();
    let at = |ms: u64| t + Duration::from_millis(ms);

    let mut s = Session::default();
    assert!(
        s.hosts(&host_table(&[(PC, 2, 0x07), (PHONE, 2, 0x01)]), &[PC], t)
            .is_some()
    );
    s.source(&PC_MEDIA, at(120));
    assert_eq!(s.tick(at(240), true, true, false, true), Wait);
    s.source(&IDLE, at(360));

    // The phone is listed first but has no playback bit; the PC keeps 02 07.
    assert!(
        s.hosts(&host_table(&[(PHONE, 2, 0x01), (PC, 2, 0x07)]), &[PC], at(480))
            .is_none(),
        "a pure list reorder must not change the priority order"
    );
    assert!(
        !s.peer_handoff,
        "the phone never showed HOST_PLAYS, so no handoff may be inferred"
    );
    assert_eq!(
        s.last_list.unwrap().0,
        [PC, PHONE],
        "the PC must stay first"
    );
}

/// Scenario 8 — the early handoff needs a 02/02 pair, and a phone call still
/// wins over any later PC playback.
#[test]
fn early_phone_priority_requires_dual_02_and_preserves_call_protection() {
    let t = Instant::now();
    let at = |ms: u64| t + Duration::from_millis(ms);

    // 02/01: the peer is not fully connected, so no 0x14 may be sent even
    // though the phone already carries HOST_PLAYS.
    let mut degraded = Session::default();
    assert!(
        degraded
            .hosts(&host_table(&[(PC, 2, 0x07), (PHONE, 2, 0x01)]), &[PC], t)
            .is_some()
    );
    degraded.source(&PC_MEDIA, at(120));
    assert!(
        degraded
            .hosts(&host_table(&[(PC, 2, 0x05), (PHONE, 1, 0x03)]), &[PC], at(240))
            .is_none(),
        "02/01 must not publish a priority list"
    );
    assert!(!degraded.both_connected && !degraded.peer_handoff);

    // 02/00 is not a connected host either.
    let mut absent = Session::default();
    assert!(
        absent
            .hosts(&host_table(&[(PC, 2, 0x07), (PHONE, 0, 0x03)]), &[PC], t)
            .is_none(),
        "02/00 must not publish a priority list"
    );
    assert!(!absent.both_connected && !absent.peer_handoff);

    // A phone call keeps the phone first and suppresses every Claim, even
    // after the PC goes silent and starts a brand-new playback.
    let mut s = Session::default();
    assert!(
        s.hosts(&host_table(&[(PC, 2, 0x07), (PHONE, 2, 0x01)]), &[PC], t)
            .is_some()
    );
    s.source(&PC_MEDIA, at(120));
    assert!(
        s.hosts(&host_table(&[(PC, 2, 0x05), (PHONE, 2, 0x03)]), &[PC], at(240))
            .is_some()
    );
    s.source(&PHONE_CALL, at(360));
    assert!(s.remote());
    let mut now = at(360);
    for _ in 0..3 {
        now += SAMPLE;
        assert_eq!(s.tick(now, false, false, false, true), Wait);
    }
    for _ in 0..6 {
        now += SAMPLE;
        let a = s.tick(now, true, true, false, true);
        assert!(!matches!(a, Claim), "a phone call must suppress Claim, got {a:?}");
    }
    assert!(
        s.priority(now, true).is_none(),
        "the phone must stay first for the whole call"
    );
    assert_eq!(s.last_list.unwrap().0, [PHONE, PC]);
}

/// Scenario 9 — after an early handoff the phone ends and the PC starts a
/// genuinely new playback. The PC must claim normally and the confirmed
/// `Local` source must restore the PC-first list.
#[test]
fn pc_new_play_after_early_handoff_reclaims_and_restores_pc_priority() {
    let t = Instant::now();
    let at = |ms: u64| t + Duration::from_millis(ms);

    let mut s = Session::default();
    assert!(
        s.hosts(&host_table(&[(PC, 2, 0x07), (PHONE, 2, 0x01)]), &[PC], t)
            .is_some()
    );
    s.source(&PC_MEDIA, at(120));
    let early = s
        .hosts(&host_table(&[(PC, 2, 0x05), (PHONE, 2, 0x03)]), &[PC], at(240))
        .expect("the flip must publish the phone-first list");
    assert_eq!(&early[7..13], &[12, 11, 10, 9, 8, 7]);

    // The phone confirms ~1.1 s later and then ends.
    s.source(&PHONE_MEDIA, at(1340));
    s.source(&IDLE, at(1400));

    // Three silent frames re-arm the switch before a brand-new PC playback.
    let mut now = at(1400);
    for _ in 0..3 {
        now += SAMPLE;
        assert_eq!(s.tick(now, false, false, false, true), Wait);
    }
    now += SAMPLE;
    assert_eq!(s.tick(now, true, true, false, true), Wait);
    now += SAMPLE;
    assert_eq!(s.tick(now, true, true, false, true), Claim);

    // The PC owns the source again; the list returns to PC-first.
    now += SAMPLE;
    s.source(&PC_MEDIA, now);
    assert_eq!(s.source, Source::Local);
    let list = s
        .priority(now, true)
        .expect("a confirmed Local source must publish the PC-first list");
    assert_eq!(&list[7..13], &[6, 5, 4, 3, 2, 1]);
    assert_eq!(&list[13..19], &[12, 11, 10, 9, 8, 7]);
}

/// Drive a confirmed dual-host session (from the stale local-owned 0x2E
/// table) to a PC `Claim` emitted while the source is `Source::Idle`.
fn idle_claim_session(t: Instant) -> (Session, Instant) {
    let at = |ms: u64| t + Duration::from_millis(ms);
    let mut s = Session::default();
    assert!(s
        .hosts(&host_table(&[(PC, 2, 0x07), (PHONE, 2, 0x01)]), &[PC], t)
        .is_some());
    s.source(&PHONE_MEDIA, at(120));
    assert!(s.priority(at(120), true).is_some());
    s.source(&IDLE, at(240));
    assert!(s.priority(at(240), true).is_none());
    let mut now = at(240);
    for _ in 0..3 {
        now += SAMPLE;
        assert_eq!(s.tick(now, false, false, false, true), Wait);
    }
    now += SAMPLE;
    assert_eq!(s.tick(now, true, true, false, true), Wait);
    now += SAMPLE;
    assert_eq!(s.tick(now, true, true, false, true), Claim);
    (s, now)
}

/// Drive a confirmed session whose source is the phone's media stream to a
/// PC `Claim` (the PC tried to take the stream back from the phone).
fn phone_media_claim_session(t: Instant) -> (Session, Instant) {
    let at = |ms: u64| t + Duration::from_millis(ms);
    let mut s = Session::default();
    assert!(s
        .hosts(&host_table(&[(PC, 2, 0x07), (PHONE, 2, 0x01)]), &[PC], t)
        .is_some());
    s.source(&PHONE_MEDIA, at(120));
    assert!(s.priority(at(120), true).is_some());
    let mut now = at(120);
    for _ in 0..3 {
        now += SAMPLE;
        assert_eq!(s.tick(now, false, false, false, true), Wait);
    }
    now += SAMPLE;
    assert_eq!(s.tick(now, true, true, false, true), Wait);
    now += SAMPLE;
    assert_eq!(s.tick(now, true, true, false, true), Claim);
    (s, now)
}

/// Scenario 10 — every confirmed Local / Remote source turn gets a fresh 0x14
/// retry budget. Ten full round trips (20 turns) must all still emit their
/// expected list, so the 8-send flood cap is per turn rather than per session.
#[test]
fn priority_budget_resets_across_confirmed_source_turns() {
    let t = Instant::now();
    let mut s = Session::default();
    assert!(s
        .hosts(&host_table(&[(PC, 2, 0x07), (PHONE, 2, 0x01)]), &[PC], t)
        .is_some());

    let mut now = t + SAMPLE;
    let mut emissions = 0;
    for _ in 0..10 {
        s.source(&PHONE_MEDIA, now);
        let list = s
            .priority(now, true)
            .expect("every confirmed Remote turn must still publish the phone-first list");
        assert_eq!(&list[7..13], &[12, 11, 10, 9, 8, 7]);
        assert_eq!(&list[13..19], &[6, 5, 4, 3, 2, 1]);
        emissions += 1;
        now += SAMPLE;

        s.source(&PC_MEDIA, now);
        let list = s
            .priority(now, true)
            .expect("every confirmed Local turn must still publish the PC-first list");
        assert_eq!(&list[7..13], &[6, 5, 4, 3, 2, 1]);
        assert_eq!(&list[13..19], &[12, 11, 10, 9, 8, 7]);
        emissions += 1;
        now += SAMPLE;
    }
    assert_eq!(emissions, 20, "10 round trips must still send all 20 priority lists");
    assert_eq!(s.lists, 1, "the last Local turn starts a fresh 8-send budget");

    // Within one unchanged (unconfirmed) turn the cap still holds: this Local
    // turn already sent once, so only seven more lists can go out.
    let mut capped = 0;
    for _ in 0..20 {
        now += Duration::from_secs(2);
        if s.priority(now, false).is_some() {
            capped += 1;
        }
    }
    assert_eq!(capped, 7, "the unconfirmed turn must stop at the 8-list cap");
    assert_eq!(s.lists, 8);
    assert!(s.priority(now + Duration::from_secs(2), false).is_none());
}

/// Scenario 11 — the PC-first 0x14 list may be sent as soon as the PC claims
/// in Idle or 0x2E acknowledges its HOST_PLAYS bit, without breaking the
/// phone-call protection that keeps the phone first for the whole call.
#[test]
fn early_pc_priority_fires_on_idle_claim_and_on_host_table_ack_without_breaking_call_protection() {
    let t = Instant::now();
    let at = |ms: u64| t + Duration::from_millis(ms);

    // (a) Phone stops -> Idle; the PC Claim must immediately emit [PC, PHONE].
    let (mut s, claim_at) = idle_claim_session(t);
    let list = s
        .priority(claim_at, true)
        .expect("a Claim in Idle must immediately publish the PC-first list");
    assert_eq!(&list[..7], &[4, 0, 4, 0, 0x14, 0, 2]);
    assert_eq!(&list[7..13], &[6, 5, 4, 3, 2, 1]);
    assert_eq!(&list[13..19], &[12, 11, 10, 9, 8, 7]);
    assert!(s.local_handoff && !s.peer_handoff);

    // The later 0x2E ack must not duplicate the list already sent.
    assert!(s
        .hosts(
            &host_table(&[(PC, 2, 0x03), (PHONE, 2, 0x05)]),
            &[PC],
            claim_at + SAMPLE
        )
        .is_none());
    assert_eq!(s.last_list.unwrap().0, [PC, PHONE]);

    // (b) A PC Claim while phone media is active: the 0x2E ack advances 0x14.
    let (mut s, claim_at) = phone_media_claim_session(t);
    assert!(s.remote());
    assert!(s.priority(claim_at, true).is_none());
    let list = s
        .hosts(
            &host_table(&[(PC, 2, 0x03), (PHONE, 2, 0x05)]),
            &[PC],
            claim_at + SAMPLE,
        )
        .expect("a HOST_PLAYS ack after a PC Claim must publish the PC-first list");
    assert_eq!(&list[7..13], &[6, 5, 4, 3, 2, 1]);
    assert_eq!(&list[13..19], &[12, 11, 10, 9, 8, 7]);
    assert!(s.local_handoff);

    // (c) During a phone call the same 0x2E must never advance PC priority.
    let mut s = Session::default();
    assert!(s
        .hosts(&host_table(&[(PC, 2, 0x07), (PHONE, 2, 0x01)]), &[PC], t)
        .is_some());
    s.source(&PHONE_CALL, at(120));
    assert!(s.remote());
    assert!(s.priority(at(120), true).is_some());
    assert!(s
        .hosts(
            &host_table(&[(PC, 2, 0x03), (PHONE, 2, 0x05)]),
            &[PC],
            at(240)
        )
        .is_none());
    assert!(!s.local_handoff && !s.peer_handoff);
    assert_eq!(s.last_list.unwrap().0, [PHONE, PC]);

    let mut now = at(240);
    for _ in 0..3 {
        now += SAMPLE;
        assert_eq!(s.tick(now, false, false, false, true), Wait);
    }
    for _ in 0..6 {
        now += SAMPLE;
        let a = s.tick(now, true, true, false, true);
        assert!(!matches!(a, Claim), "a phone call must suppress Claim, got {a:?}");
    }
    assert_eq!(s.last_list.unwrap().0, [PHONE, PC]);
}

/// Scenario 12 — the 10:21:31.820 -> 10:21:31.931 -> 10:21:32.034 trace: the
/// first phone-owned 0x2E table lingers as a stale echo after 0x0E PC_MEDIA.
/// The echo must not reverse the freshly confirmed PC-first priority; once
/// 1.5 s pass (or 0x2E first shows PC=[02 07]) the same table is genuine.
#[test]
fn stale_host_table_echo_shortly_after_local_does_not_reverse_priority() {
    let t = Instant::now();
    let at = |ms: u64| t + Duration::from_millis(ms);
    let phone_owned = host_table(&[(PHONE, 2, 0x03), (PC, 2, 0x05)]);

    let mut s = Session::default();
    assert!(s.hosts(&phone_owned, &[PC], at(0)).is_some());
    assert!(s.peer_handoff);

    // 10:21:31.931: 0x0E PC_MEDIA confirms the PC source.
    s.source(&PC_MEDIA, at(111));
    assert_eq!(s.source, Source::Local);
    let list = s
        .priority(at(111), true)
        .expect("the confirmed Local source must publish the PC-first list");
    assert_eq!(&list[7..13], &[6, 5, 4, 3, 2, 1]);
    assert_eq!(&list[13..19], &[12, 11, 10, 9, 8, 7]);
    assert!(!s.peer_handoff);

    // 10:21:32.034: the same stale 0x2E echo arrives 102 ms later.
    assert!(
        s.hosts(&phone_owned, &[PC], at(214)).is_none(),
        "the stale echo must not publish a phone-first list"
    );
    assert!(!s.peer_handoff, "the stale echo must not set peer_handoff");
    assert_eq!(
        s.last_list.unwrap().0,
        [PC, PHONE],
        "the PC-first list must stay in effect"
    );

    // Once 1.5 s have passed, the same table is genuine again.
    let list = s
        .hosts(&phone_owned, &[PC], at(111 + 1500))
        .expect("a genuine phone-owned table after 1.5 s must publish [PHONE, PC]");
    assert!(s.peer_handoff);
    assert_eq!(&list[7..13], &[12, 11, 10, 9, 8, 7]);
    assert_eq!(&list[13..19], &[6, 5, 4, 3, 2, 1]);

    // Or as soon as 0x2E first shows PC=[02 07], the echo is no longer stale.
    let mut s = Session::default();
    assert!(s.hosts(&phone_owned, &[PC], at(0)).is_some());
    s.source(&PC_MEDIA, at(111));
    assert!(s.priority(at(111), true).is_some());
    assert!(s
        .hosts(&host_table(&[(PC, 2, 0x07), (PHONE, 2, 0x01)]), &[PC], at(214))
        .is_none());
    assert!(s.local_seen_in_hosts);
    let list = s
        .hosts(&phone_owned, &[PC], at(334))
        .expect("after PC=[02 07] the same phone-owned table must flip to [PHONE, PC]");
    assert!(s.peer_handoff);
    assert_eq!(&list[7..13], &[12, 11, 10, 9, 8, 7]);
}

/// Scenario 13 — a PC Claim stuck in Idle recovers exactly once after 1200 ms
/// (never looping, never for the wrong source/mic/pull/handoff), and a stale
/// SMTC `playing == true` no longer blocks the Idle re-arm at 8 silent samples.
#[test]
fn stuck_claim_in_idle_triggers_single_recovery_after_1200ms_and_idle_rearms_with_stale_smtc() {
    let t = Instant::now();

    // (a) 600 ms is too early; 1200 ms fires once and then never again.
    let (mut s, claim_at) = idle_claim_session(t);
    assert!(
        !s.take_stuck_claim_recovery(claim_at + Duration::from_millis(600), true, false, true)
    );
    assert!(
        s.take_stuck_claim_recovery(claim_at + Duration::from_millis(1200), true, false, true)
    );
    assert!(
        !s.take_stuck_claim_recovery(claim_at + Duration::from_millis(1200), true, false, true)
    );
    assert!(
        !s.take_stuck_claim_recovery(claim_at + Duration::from_millis(2000), true, false, true)
    );
    assert!(!s.take_stuck_claim_recovery(claim_at + Duration::from_secs(9), true, false, true));

    // It must not fire for any of the disqualifying conditions either.
    let (mut s, claim_at) = idle_claim_session(t);
    s.source(&PC_MEDIA, claim_at + Duration::from_millis(1200));
    assert_eq!(s.source, Source::Local);
    assert!(
        !s.take_stuck_claim_recovery(claim_at + Duration::from_millis(1200), true, false, true)
    );

    let (mut s, claim_at) = idle_claim_session(t);
    s.source(&PHONE_MEDIA, claim_at + Duration::from_millis(1200));
    assert!(
        !s.take_stuck_claim_recovery(claim_at + Duration::from_millis(1200), true, false, true)
    );

    let (mut s, claim_at) = idle_claim_session(t);
    assert!(
        !s.take_stuck_claim_recovery(claim_at + Duration::from_millis(1200), true, true, true)
    );
    assert!(
        !s.take_stuck_claim_recovery(claim_at + Duration::from_millis(1200), true, false, false)
    );

    let (mut s, claim_at) = idle_claim_session(t);
    s.peer_handoff = true;
    assert!(
        !s.take_stuck_claim_recovery(claim_at + Duration::from_millis(1200), true, false, true)
    );
    assert!(!s.claim_recovery_sent, "a rejected recovery must not consume the one shot");

    // (b) Idle with stale SMTC `playing == true`: 3 silent samples do not
    // re-arm, 8 silent samples (~960 ms) do, and a fresh PC playback claims.
    let (mut s, claim_at) = idle_claim_session(t);
    let mut now = claim_at;
    for _ in 0..3 {
        now += SAMPLE;
        assert_eq!(s.tick(now, false, true, false, true), Wait);
    }
    assert!(!s.armed, "3 silent samples with stale SMTC playing must not re-arm");
    for _ in 0..5 {
        now += SAMPLE;
        assert_eq!(s.tick(now, false, true, false, true), Wait);
    }
    assert!(s.armed, "8 silent samples (~960 ms) in Idle must re-arm");

    while now.duration_since(claim_at) < Duration::from_millis(1900) {
        now += SAMPLE;
        assert_eq!(s.tick(now, false, true, false, true), Wait);
    }
    now += SAMPLE;
    assert_eq!(s.tick(now, true, true, false, true), Wait);
    now += SAMPLE;
    assert_eq!(s.tick(now, true, true, false, true), Claim);

    // In Remote, 8 silent samples with stale SMTC playing still never re-arm.
    let mut s = Session::default();
    assert!(s
        .hosts(&host_table(&[(PC, 2, 0x07), (PHONE, 2, 0x01)]), &[PC], t)
        .is_some());
    s.source(&PHONE_MEDIA, t + SAMPLE);
    assert!(s.remote() && !s.armed);
    let mut now = t + SAMPLE;
    for _ in 0..8 {
        now += SAMPLE;
        s.tick(now, false, true, false, true);
    }
    assert!(!s.armed, "in Remote, 8 silent samples with stale SMTC must not re-arm");
}

/// Scenario 14 — a phone HOST_PLAYS 0x2E table arriving inside the 1 s window
/// after an unacknowledged PC Claim must not flip the priority to the phone.
/// The same table is accepted once that in-flight window has expired.
#[test]
fn unacknowledged_pc_claim_in_flight_blocks_host_table_peer_handoff() {
    let t = Instant::now();
    let (mut s, claim_at) = phone_media_claim_session(t);
    let phone_owned = host_table(&[(PHONE, 2, 0x03), (PC, 2, 0x05)]);

    assert!(!s.peer_handoff);
    assert!(s.hosts(&phone_owned, &[PC], claim_at + SAMPLE).is_none());
    assert!(
        !s.peer_handoff,
        "a phone HOST_PLAYS table inside the claim window must not flip priority"
    );
    assert_eq!(s.last_list.unwrap().0, [PHONE, PC]);

    s.hosts(&phone_owned, &[PC], claim_at + Duration::from_secs(1));
    assert!(
        s.peer_handoff,
        "after the 1 s claim window the same table must be accepted"
    );
}

/// Scenario 15 — when the PC claims while the phone is `Remote`, the stuck-in-Idle
/// timer must measure 1200 ms from `max(last_claim, idle_since)` rather than firing
/// ~240 ms after `source Idle` mid-handoff (as seen at 10:53:48.745 -> 49.710 -> 49.948).
#[test]
fn stuck_claim_recovery_waits_1200ms_after_entering_idle() {
    let t = Instant::now();
    let (mut s, claim_at) = phone_media_claim_session(t);
    // Phone finishes 965 ms after PC Claim and enters Idle.
    let idle_at = claim_at + Duration::from_millis(965);
    s.source(&IDLE, idle_at);
    // 238 ms after Idle (1203 ms after Claim): must NOT fire mid-handoff!
    assert!(
        !s.take_stuck_claim_recovery(idle_at + Duration::from_millis(238), true, false, true),
        "must wait 1200 ms after entering Idle before bouncing A2DP"
    );
    // 1100 ms after Idle: still waiting for AirPods Local confirmation.
    assert!(!s.take_stuck_claim_recovery(idle_at + Duration::from_millis(1100), true, false, true));
    // 1200 ms after Idle: fires once, then never again.
    assert!(s.take_stuck_claim_recovery(idle_at + Duration::from_millis(1200), true, false, true));
    assert!(!s.take_stuck_claim_recovery(idle_at + Duration::from_millis(1500), true, false, true));
}

/// Scenario 16 — a brief (< 3 s) non-call phone interruption that ends into Idle
/// while PC audio stays continuously audible triggers `take_brief_remote_wake` once
/// after 1500 ms of Idle (releasing any absorbed PeerA2dpHeld); a real >= 3 s phone
/// media takeover or an aborted phone handoff (> 3 s in Idle) behaves safely.
#[test]
fn brief_phone_interruption_wakes_unpaused_pc_and_stale_peer_handoff_expires() {
    let t = Instant::now();
    let at = |ms: u64| t + Duration::from_millis(ms);

    // (a) Brief 1 s phone chime while PC game keeps rendering continuously.
    let mut s = Session::default();
    assert!(s.hosts(&host_table(&[(PC, 2, 0x07), (PHONE, 2, 0x01)]), &[PC], t).is_some());
    s.source(&PC_MEDIA, at(100));
    assert_eq!(s.tick(at(220), true, false, false, true), Wait);
    assert_eq!(s.tick(at(340), true, false, false, true), Wait);

    s.source(&PHONE_MEDIA, at(500));
    assert_eq!(s.tick(at(620), true, false, false, true), Wait);
    s.source(&IDLE, at(1500)); // 1 s phone chime ended
    // Before 1500 ms of Idle: must wait so track changes do not fight the phone.
    assert_eq!(s.tick(at(2500), true, false, false, true), Wait);
    assert!(!s.take_brief_remote_wake(at(2500), true, false, true));
    // At 1500 ms of Idle: wakes once to release PeerA2dpHeld, then never repeats.
    assert_eq!(s.tick(at(3000), true, false, false, true), Wait);
    assert!(s.take_brief_remote_wake(at(3000), true, false, true));
    assert!(!s.take_brief_remote_wake(at(3120), true, false, true));

    // (b) A real >= 3 s phone video does NOT trigger brief_remote_wake for a continuous game.
    let mut s = Session::default();
    assert!(s.hosts(&host_table(&[(PC, 2, 0x07), (PHONE, 2, 0x01)]), &[PC], t).is_some());
    s.source(&PHONE_MEDIA, at(500));
    assert_eq!(s.tick(at(1000), true, false, false, true), Wait);
    assert_eq!(s.tick(at(1120), true, false, false, true), Wait);
    s.source(&IDLE, at(4000)); // 3.5 s phone video
    assert!(!s.take_brief_remote_wake(at(6000), true, false, true));

    // (c) Aborted peer_handoff that stalls in Idle without ever reaching Remote expires after 3 s.
    let mut s = Session::default();
    assert!(s.hosts(&host_table(&[(PC, 2, 0x07), (PHONE, 2, 0x01)]), &[PC], t).is_some());
    s.source(&PC_MEDIA, at(100));
    assert!(s.hosts(&host_table(&[(PHONE, 2, 0x03), (PC, 2, 0x05)]), &[PC], at(500)).is_some());
    assert!(s.peer_handoff);
    s.source(&IDLE, at(600));
    assert_eq!(s.tick(at(2000), false, false, false, true), Wait);
    assert!(s.peer_handoff, "must stay set during the 3 s transition window");
    assert_eq!(s.tick(at(3600), false, false, false, true), Wait);
    assert!(!s.peer_handoff, "stale peer_handoff in Idle must expire after 3 s");
}

/// Build a confirmed dual-host session whose 0x2E table hands HOST_PLAYS to
/// the phone (`phone=[02 03], PC=[02 05]`) and enter `Source::Remote
/// { call: false }` — the phone is playing.
fn two_host_session(t: Instant) -> Session {
    let mut s = Session::default();
    assert!(s
        .hosts(&host_table(&[(PHONE, 2, 0x03), (PC, 2, 0x05)]), &[PC], t)
        .is_some());
    assert!(!s.local_plays_only(), "the phone owns HOST_PLAYS in this table");
    s.source(&PHONE_MEDIA, t);
    assert!(matches!(s.source, Source::Remote { call: false }));
    s
}

/// Scenario 17 — the 11:17:03–11:17:05 trace: a PC Claim made while the phone
/// is `Remote`, the `0x2E` HOST_PLAYS flip and the `0x0E` move into `Idle`
/// expose the `hosts-wake` / `idle-after-claim` A2DP wake signals. The first
/// `0x2E` flip must NOT wake while the phone is still `Remote` (no premature
/// AVDTP START); only the `0x0E` move into `Idle` fires `idle-after-claim`.
/// After the phone's HOST_PLAYS rebound and the 1.2 s stuck-claim recovery,
/// the second `0x2E` reflip must satisfy `hosts-wake` even though
/// `local_handoff()` is already true; a later `Source::Local` ends the 5 s
/// claim window.
#[test]
fn claim_remote_to_idle_and_recovery_hosts_reflip_expose_a2dp_wake_signals() {
    let t = Instant::now();
    let at = |ms: u64| t + Duration::from_millis(ms);

    // (a) Phone media is playing in Remote; three silent samples arm the
    // switch, then the PC starts playing and its second audible sample claims.
    let mut s = two_host_session(t);
    for i in 1..=3 {
        assert_eq!(s.tick(at(120 * i), false, false, false, true), Wait);
    }
    assert_eq!(s.tick(at(480), true, true, false, true), Wait);
    assert_eq!(s.tick(at(600), true, true, false, true), Claim);
    let claim_at = at(600);

    // (b) Immediately after the Claim: a recent claim while Remote, not Idle/Local.
    assert!(s.has_recent_claim(claim_at));
    assert!(s.remote());
    assert!(!s.is_idle());
    assert!(!s.is_local());
    assert!(!s.local_plays_only());

    // (c) 11:17:03.840: 0x2E flips HOST_PLAYS to this PC: PC=[02 03], phone=[02 05].
    let prev_local_handoff = s.local_handoff();
    let prev_local_plays_only = s.local_plays_only();
    assert!(!prev_local_handoff);
    assert!(!prev_local_plays_only);
    s.hosts(&host_table(&[(PC, 2, 0x03), (PHONE, 2, 0x05)]), &[PC], at(720));
    assert!(s.local_plays_only(), "local_plays_only must flip false -> true");
    assert!(!s.is_local());
    assert!(s.has_recent_claim(at(720)));
    assert!(s.local_handoff(), "the flip advances PC priority");
    assert!(
        s.remote(),
        "the phone is still actively streaming after the 0x2E flip"
    );
    assert!(
        !s.should_wake_a2dp_on_hosts(prev_local_handoff, prev_local_plays_only, at(720)),
        "no premature AVDTP START while the phone is still actively streaming"
    );

    // (d) 11:17:04.011: 0x0E takes Remote -> Idle; prev_remote and the recent
    // claim make the idle-after-claim wake condition hold.
    let prev_remote = s.remote();
    s.source(&IDLE, at(840));
    assert!(prev_remote);
    assert!(s.is_idle());
    assert!(s.has_recent_claim(at(840)));
    assert!(
        s.should_wake_a2dp_on_idle(prev_remote, at(840)),
        "the idle-after-claim wake must fire on 0x0E -> Idle"
    );

    // (e) 11:17:04.526: 0x2E rebounds to phone=[02 07], PC=[02 01].
    s.hosts(&host_table(&[(PHONE, 2, 0x07), (PC, 2, 0x01)]), &[PC], at(1340));
    assert!(!s.local_plays_only(), "the rebound takes HOST_PLAYS back to the phone");
    assert!(s.has_recent_claim(at(1340)), "still inside the 5 s claim window");
    assert!(!s.peer_handoff, "a claim still in flight must block the peer handoff");

    // 11:17:05.264: 1.2 s after Idle the stuck-claim recovery fires once.
    assert!(s.local_handoff(), "local_handoff is already true before recovery");
    assert!(s.take_stuck_claim_recovery(at(2040), true, false, true));
    assert!(s.local_handoff());

    // 11:17:05.307: 0x2E reflips to PC=[02 03], phone=[02 05]. Even though
    // local_handoff() is already true, prev_local_plays_only was false, so
    // the same hosts-wake condition holds again.
    let prev_local_handoff = s.local_handoff();
    let prev_local_plays_only = s.local_plays_only();
    assert!(prev_local_handoff);
    assert!(!prev_local_plays_only);
    s.hosts(&host_table(&[(PC, 2, 0x03), (PHONE, 2, 0x05)]), &[PC], at(2083));
    assert!(s.local_plays_only());
    assert!(s.has_recent_claim(at(2083)));
    assert!(s.is_idle() && !s.remote(), "the recovery happens in Idle");
    assert!(
        s.should_wake_a2dp_on_hosts(prev_local_handoff, prev_local_plays_only, at(2083)),
        "hosts-wake must still hold after local_handoff() was already true"
    );

    // (f) Source::Local arrives; only after 5 s does the claim window expire.
    s.source(&PC_MEDIA, at(2200));
    assert!(s.is_local());
    assert!(s.has_recent_claim(at(2200)));
    assert!(!s.has_recent_claim(claim_at + Duration::from_secs(5) + Duration::from_millis(1)));
}

/// Scenario 18 — `has_recent_claim` never reports a claim that was not made,
/// and stays false for the whole `Source::Remote { call: true }` phone call so
/// the call protection is never disturbed.
#[test]
fn has_recent_claim_is_false_during_phone_call_or_without_claim() {
    let t = Instant::now();
    let at = |ms: u64| t + Duration::from_millis(ms);

    // (a) No Claim has ever been issued: the confirmed dual-host session and
    // its Remote source never report a recent Claim.
    let mut s = Session::default();
    assert!(s
        .hosts(&host_table(&[(PC, 2, 0x07), (PHONE, 2, 0x01)]), &[PC], t)
        .is_some());
    assert!(s.has_peer());
    assert!(!s.has_recent_claim(t));
    s.source(&PHONE_MEDIA, at(120));
    assert!(s.remote());
    for ms in [120, 240, 360, 480, 600, 1200, 5000] {
        assert!(!s.has_recent_claim(at(ms)), "no Claim was ever made at {ms} ms");
    }

    // (b) During Source::Remote { call: true } even a freshly stamped claim
    // is rejected for the whole 5 s window.
    let mut call = Session::default();
    assert!(call
        .hosts(&host_table(&[(PC, 2, 0x07), (PHONE, 2, 0x01)]), &[PC], t)
        .is_some());
    call.source(&PHONE_CALL, at(120));
    assert!(matches!(call.source, Source::Remote { call: true }));
    assert!(!call.has_recent_claim(at(120)));
    call.last_claim = Some(at(120));
    for ms in (0..=5000).step_by(120) {
        assert!(
            !call.has_recent_claim(at(120 + ms)),
            "a phone call must keep has_recent_claim false at +{ms} ms"
        );
    }
}

/// Scenario 19 — a PC Claim while the phone is `Remote { call: false }`
/// followed directly by a `0x0E` `Remote -> Idle` transition (before any
/// `0x2E` HOST_PLAYS flip) must expose the idle-after-claim wake, set
/// `local_handoff()`, and immediately publish the PC-first [PC, PHONE] list.
/// The same `Remote { call: true } -> Idle` during a phone call must not.
#[test]
fn remote_to_idle_after_claim_sets_local_handoff_before_host_table_flip() {
    let t = Instant::now();
    let at = |ms: u64| t + Duration::from_millis(ms);

    // (a) Phone is Remote { call: false } and the PC Claim is in flight.
    let (mut s, claim_at) = phone_media_claim_session(t);
    assert!(matches!(s.source, Source::Remote { call: false }));
    assert_eq!(claim_at, at(720));
    assert!(!s.local_handoff());

    // 0x0E moves Remote -> Idle before any 0x2E HOST_PLAYS flip arrives.
    let prev_remote = s.remote();
    assert!(prev_remote);
    s.source(&IDLE, at(840));
    assert!(s.is_idle());
    assert!(
        s.should_wake_a2dp_on_idle(prev_remote, at(840)),
        "0x0E Remote -> Idle after a recent PC Claim must expose idle-after-claim"
    );
    assert!(
        s.local_handoff(),
        "the Idle transition must set local_handoff()"
    );

    let list = s
        .priority(at(840), true)
        .expect("local_handoff must immediately publish the PC-first list");
    assert_eq!(&list[7..13], &[6, 5, 4, 3, 2, 1]);
    assert_eq!(&list[13..19], &[12, 11, 10, 9, 8, 7]);

    // (b) The same transition during a phone call must not wake the A2DP link.
    let (mut call, call_claim_at) = phone_media_claim_session(t);
    call.source(&PHONE_CALL, call_claim_at + SAMPLE);
    assert!(matches!(call.source, Source::Remote { call: true }));
    assert!(!call.local_handoff());
    let prev_remote = call.remote();
    assert!(prev_remote);
    call.source(&IDLE, call_claim_at + 2 * SAMPLE);
    assert!(call.is_idle());
    assert!(
        !call.local_handoff(),
        "a phone call must not set local_handoff()"
    );
    assert!(
        !call.should_wake_a2dp_on_idle(prev_remote, call_claim_at + 2 * SAMPLE),
        "a phone call must not expose the idle-after-claim wake"
    );
}

/// Scenario 20 — the 15:03:06 dual-host first-play bug: when dual-host is
/// confirmed and the phone owns priority (`phone=02 03, pc=02 05`, `Idle` or
/// `Remote`), `should_hold_windows_start` MUST return `true` so the bridge
/// holds Windows' premature AVDTP START until AAP Claim runs first; once
/// `0x2E` flips to PC (`pc=02 07, phone=02 01`) or `Source::Local` arrives,
/// or on single-host / pull disabled / mic active, it MUST return `false`.
#[test]
fn peer_owned_dual_host_holds_windows_start_until_pc_claims_and_releases_on_single_host() {
    let t = Instant::now();
    let at = |ms: u64| t + Duration::from_millis(ms);

    // Single-host (not confirmed): never hold Windows AVDTP START.
    let mut s = Session::default();
    assert!(!s.should_hold_windows_start(true, false));

    // Fresh silent dual-host join: phone=02 03, pc=02 05, source Idle.
    s.preconnected = true;
    s.armed = true;
    let _ = s.hosts(&host_table(&[(PHONE, 2, 0x03), (PC, 2, 0x05)]), &[PC], at(0));
    s.source(&IDLE, at(10));
    assert!(s.confirmed());
    assert!(s.should_hold_windows_start(true, false));
    // Auto-pull disabled or mic active must never hold Windows START.
    assert!(!s.should_hold_windows_start(false, false));
    assert!(!s.should_hold_windows_start(true, true));

    // PC plays -> Claim sent, still waiting for 0x2E flip (peer still owns HOST_PLAYS).
    assert_eq!(s.tick(at(100), true, true, false, true), Wait);
    assert_eq!(s.tick(at(220), true, true, false, true), Claim);
    assert!(
        s.should_hold_windows_start(true, false),
        "keep hold active across the ~17 ms window until AirPods flips 0x2E to PC"
    );

    // AirPods flips 0x2E to pc=02 07, phone=02 01 -> hold clears cleanly.
    let _ = s.hosts(&host_table(&[(PC, 2, 0x07), (PHONE, 2, 0x01)]), &[PC], at(240));
    assert!(!s.should_hold_windows_start(true, false));

    // After Local -> Idle while PC still owns 0x2E (02 07), do NOT hold next PC play.
    s.source(&PC_MEDIA, at(300));
    assert!(!s.should_hold_windows_start(true, false));
    s.source(&IDLE, at(10_000));
    assert!(!s.should_hold_windows_start(true, false));

    // Phone starts playing -> 0x2E flips to phone=02 03 & Remote -> hold re-enables!
    let _ = s.hosts(&host_table(&[(PHONE, 2, 0x03), (PC, 2, 0x05)]), &[PC], at(12_000));
    assert!(s.should_hold_windows_start(true, false));
    s.source(&PHONE_MEDIA, at(12_200));
    assert!(s.should_hold_windows_start(true, false));

    // Phone drops out (downgrade below 02/02 and Idle) -> unconfirmed -> hold clears!
    s.source(&IDLE, at(15_000));
    let _ = s.hosts(&host_table(&[(PC, 2, 0x07), (PHONE, 0, 0x01)]), &[PC], at(15_100));
    assert!(!s.confirmed());
    assert!(!s.should_hold_windows_start(true, false));
}
