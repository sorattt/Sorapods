//! Experimental two-host switching. Protocol and timing based on EarPort
//! (tipi.c, handoff.c, aap_protocol.c, GPL-3.0-or-later, EarPort Contributors).
use crate::{aap, driver::Driver, log, routing_sdp::Registration};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub struct Router {
    pub registration: Registration,
    pub session: Session,
}

impl Router {
    pub fn new() -> std::io::Result<Self> {
        Ok(Self {
            registration: Registration::new()?,
            session: Session::default(),
        })
    }

    pub fn open(&mut self, drv: &Driver, preconnected: bool) {
        self.session = Session {
            armed: true,
            preconnected,
            ..Session::default()
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let mut state = [
            4, 0, 4, 0, 0x44, 0, 14, 0, 3, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        state[14..18].copy_from_slice(&(now.as_secs() as u32).to_le_bytes());
        send(drv, &[4, 0, 4, 0, 0x44, 0, 4, 0, 2, 0, 3, 7], "score");
        send(drv, &state, "state");
    }
}

pub fn send(drv: &Driver, packet: &[u8], label: &str) {
    match drv.send(packet) {
        Ok(_) => log(&format!("routing: sent {label}")),
        Err(e) => log(&format!("routing: {label} failed: {e}")),
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq)]
enum Source {
    #[default]
    Unknown,
    Local,
    Idle,
    Remote {
        call: bool,
    },
}

#[derive(Debug, PartialEq)]
pub enum Action {
    Pause(Instant),
    Resume(Instant),
    Claim,
    Wait,
}

#[derive(Default)]
pub struct Session {
    pair: Option<(u64, u64)>,
    confirmed: bool,
    both_connected: bool,
    early_source: Option<([u8; 13], Instant)>,
    local_plays: bool,
    peer_plays: bool,
    /// Host table (0x2E) explicitly shifted HOST_PLAYS (bit 1) from this PC to
    /// the peer while both remain 02-connected. Lets us send the phone-first
    /// 0x14 priority list immediately instead of waiting ~1.1 s for 0x0E Remote.
    peer_handoff: bool,
    /// When `peer_handoff` was set, so an aborted phone handoff that stalls in
    /// Idle without ever reaching Remote expires automatically after 3 s.
    peer_handoff_at: Option<Instant>,
    /// PC actively claimed audio (in Idle, or acknowledged by 0x2E flipping
    /// HOST_PLAYS to this PC while both remain 02-connected). Lets us send the
    /// PC-first 0x14 priority list immediately instead of waiting for 0x0E Local.
    local_handoff: bool,
    /// Timestamp of the last 0x0E transition to Source::Local, used to filter
    /// stale pre-Local 0x2E echoes arriving before 0x2E catches up to PC.
    local_source_at: Option<Instant>,
    /// True once 0x2E has reported local_plays == true since Source::Local.
    local_seen_in_hosts: bool,
    /// Timestamp of the last 0x0E transition to Source::Idle, so stuck-claim
    /// recovery waits 1.2 s after entering Idle rather than firing mid-handoff.
    idle_since: Option<Instant>,
    /// Set when a brief (< 3 s) non-call phone interruption ends into Idle, so
    /// an uninterrupted PC stream (e.g. a game whose PeerA2dpHeld was set) can
    /// wake once after 1.5 s of Idle without disturbing normal pause/claim rules.
    brief_remote_idle: Option<Instant>,
    /// Until an actual source or new playback arrives, do not infer PC
    /// ownership from the initial (often stale) 0x2E table on a silent join.
    preconnected: bool,
    last_list: Option<([u64; 2], Instant)>,
    lists: u8,
    source: Source,
    taken: Option<Instant>,
    pause_attempted: bool,
    resume: Option<(Instant, Instant)>,
    audible: u8,
    silent: u8,
    armed: bool,
    last_claim: Option<Instant>,
    claim_recovery_sent: bool,
    awaiting_local: bool,
}

impl Session {
    pub fn has_peer(&self) -> bool {
        self.pair.is_some()
    }

    pub fn confirmed(&self) -> bool {
        self.confirmed
    }

    /// True while a confirmed dual-host pair currently gives audio priority to
    /// the peer (phone) rather than this PC — meaning Windows' raw AVDTP START
    /// should be held locally until our AAP Claim + priority list runs first.
    pub fn should_hold_windows_start(&self, pull: bool, mic: bool) -> bool {
        if !self.confirmed || !pull || mic {
            return false;
        }
        match self.source {
            Source::Local => false,
            Source::Remote { .. } => true,
            Source::Idle | Source::Unknown => {
                self.peer_handoff
                    || self.preconnected
                    || (self.peer_plays && !self.local_plays)
            }
        }
    }

    pub fn remote(&self) -> bool {
        matches!(self.source, Source::Remote { .. })
    }

    pub fn is_idle(&self) -> bool {
        self.source == Source::Idle
    }

    pub fn is_local(&self) -> bool {
        self.source == Source::Local
    }

    pub fn local_handoff(&self) -> bool {
        self.local_handoff
    }

    pub fn local_plays_only(&self) -> bool {
        self.local_plays && !self.peer_plays
    }

    /// True while a recent non-call PC playback claim is still awaiting AirPods
    /// `Source::Local` confirmation, used to wake a peer-held A2DP stream right
    /// as the AirPods flip `0x2E` to PC or leave `Remote` into `Idle`.
    pub fn has_recent_claim(&self, now: Instant) -> bool {
        self.confirmed
            && !self.preconnected
            && self.source != Source::Remote { call: true }
            && self
                .last_claim
                .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(5))
    }

    /// True when a `0x2E` host-table update should wake a peer-held A2DP stream:
    /// requires a recent PC claim, PC owning HOST_PLAYS, and the phone no longer
    /// actively streaming (`!remote()`), so we never slam AVDTP START into an
    /// active remote stream before the phone releases audio.
    pub fn should_wake_a2dp_on_hosts(
        &self,
        prev_local_handoff: bool,
        prev_local_plays_only: bool,
        now: Instant,
    ) -> bool {
        !self.is_local()
            && !self.remote()
            && self.local_plays_only()
            && self.has_recent_claim(now)
            && (!prev_local_handoff || !prev_local_plays_only)
    }

    /// True when a `0x0E` source transition from `Remote` to `Idle` should wake
    /// a peer-held A2DP stream after a recent PC playback claim.
    pub fn should_wake_a2dp_on_idle(&self, prev_remote: bool, now: Instant) -> bool {
        prev_remote && self.is_idle() && self.has_recent_claim(now)
    }

    // Only a recent PC claim made under phone protection can re-arm the
    // output on acknowledgement. An Idle notification alone is insufficient.
    pub fn take_local_ack(&mut self, now: Instant) -> bool {
        if !self.awaiting_local || self.source != Source::Local {
            return false;
        }
        self.awaiting_local = false;
        self.confirmed && self.last_claim.is_some_and(|at|
            now.saturating_duration_since(at) < Duration::from_secs(5))
    }

    pub fn holds_player(&self, key: Instant) -> bool {
        self.taken == Some(key) || self.resume.is_some_and(|(_, start)| start == key)
    }

    /// Fires at most once per PC playback claim when the PC stays audible while
    /// the AirPods remain stuck in `Source::Idle` past 1.2 s after both the
    /// claim and entering Idle (preventing spurious bounces mid-Remote->Idle).
    pub fn take_stuck_claim_recovery(
        &mut self,
        now: Instant,
        audible: bool,
        mic: bool,
        pull: bool,
    ) -> bool {
        if !self.confirmed
            || !pull
            || mic
            || !audible
            || self.audible < 2
            || self.source != Source::Idle
            || self.peer_handoff
            || self.claim_recovery_sent
        {
            return false;
        }
        let reference = match (self.last_claim, self.idle_since) {
            (Some(claim), Some(idle)) => claim.max(idle),
            (Some(claim), None) => claim,
            _ => return false,
        };
        let elapsed = now.saturating_duration_since(reference);
        if elapsed < Duration::from_millis(1200) || elapsed >= Duration::from_secs(8) {
            return false;
        }
        self.claim_recovery_sent = true;
        self.local_handoff = true;
        true
    }

    /// Fires at most once after a brief (< 3 s) non-call phone interruption
    /// ends into `Source::Idle` and stays Idle for 1.5 s while PC audio is
    /// still continuously audible (e.g. a game muted by `PeerA2dpHeld`).
    pub fn take_brief_remote_wake(
        &mut self,
        now: Instant,
        audible: bool,
        mic: bool,
        pull: bool,
    ) -> bool {
        let Some(idle_at) = self.brief_remote_idle else {
            return false;
        };
        if self.source != Source::Idle || now.saturating_duration_since(idle_at) >= Duration::from_secs(8) {
            self.brief_remote_idle = None;
            return false;
        }
        if !self.confirmed
            || !pull
            || mic
            || !audible
            || self.audible < 2
            || self.peer_handoff
            || now.saturating_duration_since(idle_at) < Duration::from_millis(1500)
        {
            return false;
        }
        self.brief_remote_idle = None;
        self.local_handoff = true;
        true
    }

    // 0x2E lists addresses in network order. Require exactly one known
    // local radio and one connected peer. Never displace a third host.
    pub fn hosts(&mut self, data: &[u8], radios: &[u64], now: Instant) -> Option<[u8; 19]> {
        if !data.starts_with(&[4, 0, 4, 0, 0x2e, 0, 1])
            || data.len() < 9
            || data.len() != 9 + 8 * data[8] as usize
        {
            return None;
        }
        let hosts = aap::parse_connected_devices(data)?;
        let mut locals = hosts.iter().filter(|h| radios.contains(&h.0));
        let mut others = hosts.iter().filter(|h| !radios.contains(&h.0));
        let pair = match (locals.next(), others.next()) {
            (Some(&(local, [a @ (1 | 2), local_flags])), Some(&(peer, [b @ (1 | 2), peer_flags])))
                if hosts.len() == 2 && local != 0 && peer != 0 =>
            {
                Some((local, peer, local_flags, peer_flags, a == 2 && b == 2))
            }
            _ => None,
        };
        let addresses = pair.map(|(a, b, _, _, _)| (a, b));
        if self.pair != addresses {
            #[cfg(not(test))]
            if self.pair.is_some() {
                log("routing: shared link ended");
            }
            self.pair = addresses;
            self.awaiting_local = false;
            self.confirmed = false;
            self.local_plays = false;
            self.peer_plays = false;
            self.peer_handoff = false;
            self.peer_handoff_at = None;
            self.local_handoff = false;
            self.local_source_at = None;
            self.local_seen_in_hosts = false;
            self.idle_since = None;
            self.brief_remote_idle = None;
            self.claim_recovery_sent = false;
            self.last_list = None;
            self.lists = 0;
            self.source = Source::Unknown;
            self.taken = None;
            self.resume = None;
            self.pause_attempted = false;
            #[cfg(not(test))]
            if pair.is_some_and(|p| !p.4) {
                log("routing: peer pending, awaiting audio source or connected table");
            }
        }
        self.both_connected = pair.is_some_and(|p| p.4);
        let (_, _, local_flags, peer_flags, connected) = pair?;
        if connected && !self.confirmed {
            self.confirmed = true;
            #[cfg(not(test))]
            log("routing: two hosts connected");
        } else if !connected && !self.remote() && self.confirmed {
            // Issue 04a: host table downgraded from 02/02 to 02/01 without any
            // active remote audio source — drop stale dual-host confirmation
            // until 02/02 returns or a real 0x0E remote source arrives.
            self.confirmed = false;
            #[cfg(not(test))]
            log("routing: host table downgraded below 02/02, awaiting re-confirmation");
        }
        if let Some((packet, t)) = self.early_source.take() {
            if now.duration_since(t) <= Duration::from_secs(3) {
                self.source(&packet, now);
            }
        }
        let prev_local_plays = self.local_plays;
        let prev_peer_plays = self.peer_plays;
        let local_plays = local_flags & 2 != 0;
        let peer_plays = peer_flags & 2 != 0;
        self.local_plays = local_plays;
        self.peer_plays = peer_plays;

        if connected {
            if local_plays && !peer_plays {
                self.peer_handoff = false;
                self.peer_handoff_at = None;
                self.local_seen_in_hosts = true;
                let recent_pc_claim = !self.preconnected
                    && self.source != Source::Remote { call: true }
                    && self
                        .last_claim
                        .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(5));
                if recent_pc_claim && self.source != Source::Local && !self.local_handoff {
                    self.local_handoff = true;
                    #[cfg(not(test))]
                    log("routing: local playback flag in host table after claim — advancing PC priority");
                }
            } else if peer_plays && !local_plays {
                // Only advance phone priority on a genuine HOST_PLAYS ownership
                // shift (e.g. phone=[02 03], PC=[02 05]), never on an idle list
                // reorder where PC still holds HOST_PLAYS (02 07), during an
                // unacknowledged PC claim in flight, or on a stale pre-Local
                // echo right after 0x0E Local before 0x2E has caught up.
                let flipped_to_peer = prev_local_plays || !prev_peer_plays;
                let peer_claiming_transition =
                    (peer_flags & 0x06) == 0x02 && (local_flags & 0x06) == 0x04;
                let pc_claim_inflight = self.source != Source::Local
                    && self
                        .last_claim
                        .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(1));
                let stale_local_echo = self.source == Source::Local
                    && !self.local_seen_in_hosts
                    && !flipped_to_peer
                    && self
                        .local_source_at
                        .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_millis(1500));
                if (flipped_to_peer || peer_claiming_transition)
                    && !pc_claim_inflight
                    && !stale_local_echo
                {
                    self.local_handoff = false;
                    self.brief_remote_idle = None;
                    if !self.peer_handoff {
                        self.peer_handoff = true;
                        self.peer_handoff_at = Some(now);
                        #[cfg(not(test))]
                        log("routing: peer playback flag in host table — advancing phone priority");
                    }
                    // Keep an uninterrupted PC stream from sending Claim during
                    // the 0x2E -> Idle -> Remote transition window.
                    if self.audible > 0 || self.source == Source::Local {
                        self.armed = false;
                        self.preconnected = false;
                        self.silent = 0;
                    }
                }
            }
        } else {
            self.peer_handoff = false;
            self.peer_handoff_at = None;
            self.local_handoff = false;
        }
        // Status 01 alone cannot prove dual connectivity. Only list a pair
        // when both entries are 02, even if 0x0E confirms a remote source.
        self.priority(now, local_flags & 1 != 0)
    }

    // On Pro 1 the host table can stop changing while the actual audio source
    // moves. Prefer that source over stale playback flags, keep order on idle.
    pub fn priority(&mut self, now: Instant, listed: bool) -> Option<[u8; 19]> {
        let (local, peer) = self.pair?;
        if !self.both_connected {
            return None;
        }
        let local_first = match self.source {
            Source::Remote { call: true } => false,
            Source::Remote { .. } if self.local_handoff => true,
            Source::Remote { .. } => false,
            _ if self.peer_handoff => false,
            _ if self.local_handoff => true,
            Source::Local => true,
            Source::Idle | Source::Unknown if self.preconnected => false,
            Source::Idle => self
                .last_list
                .map_or(self.local_plays, |(last, _)| last[0] == local),
            Source::Unknown => self.local_plays,
        };
        let order = if local_first {
            [local, peer]
        } else {
            [peer, local]
        };
        if self.lists >= 8
            || self.last_list.is_some_and(|(last, t)| {
                last == order && (listed || now.duration_since(t) < Duration::from_secs(2))
            })
        {
            return None;
        }
        self.last_list = Some((order, now));
        self.lists += 1;
        let mut packet = [0; 19];
        packet[..7].copy_from_slice(&[4, 0, 4, 0, 0x14, 0, 2]);
        packet[7..13].copy_from_slice(&order[0].to_le_bytes()[..6]);
        packet[13..].copy_from_slice(&order[1].to_le_bytes()[..6]);
        Some(packet)
    }

    pub fn source(&mut self, data: &[u8], now: Instant) {
        if data.len() < 13 || !data.starts_with(&[4, 0, 4, 0, 0x0e, 0]) {
            return;
        }
        let Some((local, peer)) = self.pair else {
            // The source can arrive before the second host finishes connecting.
            self.early_source = Some((data[..13].try_into().unwrap(), now));
            return;
        };
        let mut addr = [0; 8];
        addr[..6].copy_from_slice(&data[6..12]);
        let next = match (data[12], u64::from_le_bytes(addr)) {
            (0, _) => Source::Idle,
            (1 | 2, a) if a == local => Source::Local,
            (kind @ (1 | 2), a) if a == peer => Source::Remote {
                call: kind == 1 || self.source == Source::Remote { call: true },
            },
            _ => return,
        };
        if next == self.source {
            return;
        }
        // Each firmware-confirmed Local / Remote turn gets a fresh per-turn
        // 0x14 retry budget while preserving the 8-send flood cap within any
        // single unconfirmed turn.
        if matches!(next, Source::Local | Source::Remote { .. }) {
            self.lists = 0;
        }
        // A peer 0x0E report can prove ownership of the stream even when the
        // last 0x2E table reads 02/01, which is what keeps pause/call
        // protection and player recovery working. But once no peer source is
        // active, a confirmation kept from an earlier 02/02 table has no
        // basis left. Drop it so a later local playback cannot send a Claim
        // on a one-host connection.
        if !self.both_connected && !matches!(next, Source::Remote { .. }) {
            if self.confirmed {
                #[cfg(not(test))]
                log("routing: peer source ended without 02/02, revoking confirmation");
            }
            self.confirmed = false;
        }
        // The first Local acknowledgement can be followed immediately by
        // Idle as the game reopens its stream. Keep the two-second guard
        // across that bounce, but let a phone handoff start a new session.
        if matches!(next, Source::Remote { .. }) {
            self.last_claim = None;
            self.claim_recovery_sent = false;
            self.peer_handoff = false;
            self.peer_handoff_at = None;
            self.local_handoff = false;
            self.local_source_at = None;
            self.local_seen_in_hosts = false;
            self.idle_since = None;
            self.brief_remote_idle = None;
        }
        if next == Source::Local {
            self.preconnected = false;
            self.peer_handoff = false;
            self.peer_handoff_at = None;
            self.local_handoff = false;
            self.claim_recovery_sent = false;
            self.local_source_at = Some(now);
            self.local_seen_in_hosts = self.local_plays;
            self.idle_since = None;
            self.brief_remote_idle = None;
        }
        if next == Source::Idle {
            self.local_source_at = None;
            self.local_seen_in_hosts = false;
            self.idle_since = Some(now);
            if self.remote() && self.has_recent_claim(now) {
                self.local_handoff = true;
            }
        }
        match next {
            Source::Remote { .. } => {
                if !self.confirmed {
                    self.confirmed = true;
                    #[cfg(not(test))]
                    log("routing: peer confirmed by audio source");
                }
                if !self.remote() {
                    self.taken = Some(now);
                    self.pause_attempted = false;
                    // A short gap in a phone session must not lose its paused player.
                    if let Some((_, key)) = self.resume.take() {
                        self.taken = Some(key);
                        self.pause_attempted = true;
                    }
                    // A phone already playing at the time of a silent join
                    // hasn't taken over a PC stream. The user may start a
                    // video on the PC before the handshake even finishes —
                    // ONLY when the PC wasn't already rendering audio (Issue 04b:
                    // an already-audible continuous game must NOT claim on its
                    // second sample right after the phone starts playing).
                    let allow_first_play = self.preconnected
                        && self.audible == 0
                        && next == Source::Remote { call: false };
                    self.armed &= allow_first_play;
                    if !allow_first_play {
                        self.preconnected = false;
                    }
                    self.silent = 0;
                }
            }
            Source::Idle => {
                if let Some(start) = self.taken.take() {
                    if self.pause_attempted
                        && (self.source == Source::Remote { call: true }
                            || now.duration_since(start) < Duration::from_secs(20))
                    {
                        self.resume = Some((now, start));
                    }
                    if matches!(self.source, Source::Remote { call: false })
                        && now.saturating_duration_since(start) < Duration::from_secs(3)
                    {
                        self.brief_remote_idle = Some(now);
                    }
                }
            }
            _ => {
                self.resume = None;
                self.taken = None;
            }
        }
        #[cfg(not(test))]
        log(&format!("routing: source {next:?}"));
        self.source = next;
    }

    // Preserve both links. An ongoing game can request audio once on removal.
    pub fn in_case(&mut self) -> Action {
        self.audible = 0;
        self.silent = 0;
        self.last_claim = None;
        self.claim_recovery_sent = false;
        self.peer_handoff = false;
        self.peer_handoff_at = None;
        self.local_handoff = false;
        self.local_source_at = None;
        self.local_seen_in_hosts = false;
        self.idle_since = None;
        self.brief_remote_idle = None;
        self.armed = !self.remote();
        self.preconnected = !self.remote();
        self.resume = None;
        Action::Wait
    }

    // Called by the 120 ms playback watcher. An uninterrupted stream never
    // counts as a new local play after a phone takeover.
    pub fn tick(
        &mut self,
        now: Instant,
        audible: bool,
        playing: bool,
        mic: bool,
        pull: bool,
    ) -> Action {
        if self.peer_handoff
            && self.source == Source::Idle
            && self
                .peer_handoff_at
                .is_some_and(|at| now.saturating_duration_since(at) >= Duration::from_secs(3))
        {
            self.peer_handoff = false;
            self.peer_handoff_at = None;
        }
        if audible {
            self.silent = 0;
            self.audible = self.audible.saturating_add(1);
        } else {
            self.audible = 0;
            self.silent = self.silent.saturating_add(1);
            if self.silent >= 3
                && (!playing || (self.source == Source::Idle && !self.peer_handoff && self.silent >= 8))
            {
                self.armed = true;
            }
        }
        if let Some((end, key)) = self.resume {
            if playing || audible || mic {
                self.resume = None;
            } else if now.duration_since(end) >= Duration::from_millis(1500) {
                self.resume = None;
                return Action::Resume(key);
            }
        }
        if !self.confirmed {
            return Action::Wait;
        }
        let call = self.source == Source::Remote { call: true };
        if self.armed && self.audible != 0 {
            // A player started after the phone took over. Do not pause that
            // new player while waiting for its second audible sample.
            if self.audible < 2 {
                return Action::Wait;
            }
            self.armed = false;
            self.pause_attempted = true;
            if pull
                && !mic
                && !call
                && (self.preconnected || !self.local_plays || self.remote() || self.source == Source::Idle)
                && self.source != Source::Local
            {
                // Windows briefly drops the meter when swapping endpoints.
                // Ignore short meter gaps while the initial stream settles.
                if self.last_claim.is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(2)) {
                    return Action::Wait;
                }
                self.awaiting_local = self.remote();
                self.last_claim = Some(now);
                self.claim_recovery_sent = false;
                self.preconnected = false;
                self.peer_handoff = false;
                self.peer_handoff_at = None;
                self.brief_remote_idle = None;
                if !self.remote() {
                    self.local_handoff = true;
                }
                return Action::Claim;
            }
        }
        if let Some(start) = self.taken {
            if !self.pause_attempted
                && (call || now.duration_since(start) >= Duration::from_millis(300))
            {
                self.pause_attempted = true;
                if !mic && playing {
                    return Action::Pause(start);
                }
            }
        }
        Action::Wait
    }
}

#[cfg(test)]
mod latency_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use Action::*;

    const PC: u64 = 0x010203040506;
    const TABLE: [u8; 25] = [
        4, 0, 4, 0, 0x2e, 0, 1, 0, 2, 1, 2, 3, 4, 5, 6, 2, 2, 7, 8, 9, 10, 11, 12, 2, 0,
    ];
    const PHONE: [u8; 13] = [4, 0, 4, 0, 14, 0, 12, 11, 10, 9, 8, 7, 2];
    const IDLE: [u8; 13] = [4, 0, 4, 0, 14, 0, 0, 0, 0, 0, 0, 0, 0];
    const S: Duration = Duration::from_secs(1);

    fn shared(t: Instant) -> Session {
        let mut s = Session::default();
        assert!(s.hosts(&TABLE, &[PC], t).is_some());
        s
    }

    #[test]
    fn issue02_only_confirmed_local_takeover_rearms_output_once() {
        let t = Instant::now();
        let mut s = shared(t);
        s.source(&PHONE, t);
        for i in 1..=3 {
            s.tick(t + S * i, false, false, false, true);
        }
        assert_eq!(s.tick(t + S * 4, true, false, false, true), Wait);
        assert_eq!(s.tick(t + S * 5, true, false, false, true), Claim);
        assert!(!s.take_local_ack(t + S * 5));
        s.source(&IDLE, t + S * 5);
        assert!(!s.take_local_ack(t + S * 5));
        s.source(&[4, 0, 4, 0, 14, 0, 6, 5, 4, 3, 2, 1, 2], t + S * 6);
        assert!(s.take_local_ack(t + S * 6));
        assert!(!s.take_local_ack(t + S * 6));
    }

    #[test]
    fn local_ack_then_immediate_idle_does_not_repeat_claim() {
        let t = Instant::now();
        let mut s = shared(t);
        s.in_case();
        let at = |ms| t + Duration::from_millis(ms);
        assert_eq!(s.tick(t, true, false, false, true), Wait);
        assert_eq!(s.tick(at(120), true, false, false, true), Claim);
        s.source(&[4, 0, 4, 0, 14, 0, 6, 5, 4, 3, 2, 1, 2], at(532));
        s.source(&IDLE, at(649));
        for ms in [650, 770, 890] {
            assert_eq!(s.tick(at(ms), false, false, false, true), Wait);
        }
        assert_eq!(s.tick(at(1010), true, false, false, true), Wait);
        assert_eq!(s.tick(at(1130), true, false, false, true), Wait);
        s.source(&PHONE, at(1160));
        assert!(s.last_claim.is_none());
    }

    #[test]
    fn endpoint_gap_during_initial_claim_does_not_send_twice() {
        let t = Instant::now();
        let mut s = shared(t);
        s.source(&IDLE, t);
        s.in_case();
        let mut claims = 0;
        for (i, sound) in [true, true, false, false, false, true, true].into_iter().enumerate() {
            if s.tick(t + Duration::from_millis(120 * i as u64), sound, false, false, true) == Claim {
                claims += 1;
            }
        }
        assert_eq!(claims, 1);
        for _ in 0..3 { s.tick(t + 3*S, false, false, false, true); }
        s.tick(t + 4*S, true, false, false, true);
        assert_eq!(s.tick(t + 5*S, true, false, false, true), Claim);
    }

    #[test]
    fn running_game_rearms_on_removal_without_overriding_phone() {
        let t = Instant::now();
        let mut s = shared(t);
        for _ in 0..20 {
            assert_eq!(s.in_case(), Wait);
        }
        assert_eq!(s.tick(t, true, false, false, true), Wait);
        assert_eq!(s.tick(t + S, true, false, false, true), Claim);
        assert_eq!(s.tick(t + 2*S, true, false, false, true), Wait);
        for kind in [1, 2] {
            let mut phone = PHONE;
            phone[12] = kind;
            let mut s = shared(t);
            s.source(&phone, t);
            assert_eq!(s.in_case(), Wait);
            for i in 1..=4 {
                assert_eq!(s.tick(t + i*S, true, false, false, true), Wait);
            }
        }
    }

    #[test]
    fn silent_join_keeps_phone_first_until_real_pc_playback() {
        let t = Instant::now();
        let mut s = Session { preconnected: true, armed: true, ..Session::default() };
        let list = s.hosts(&TABLE, &[PC], t).unwrap();
        assert_eq!(&list[7..13], &[12, 11, 10, 9, 8, 7]);
        // Local "playing" flag in the table, but no source report yet.
        assert_eq!(s.tick(t, false, false, false, true), Wait);
        assert_eq!(s.tick(t + S, true, true, false, true), Wait);
        assert_eq!(s.tick(t + 2*S, true, true, false, true), Claim);
        assert_eq!(s.tick(t + 3*S, true, true, false, true), Wait);
        s.source(&[4, 0, 4, 0, 14, 0, 6, 5, 4, 3, 2, 1, 2], t + 4*S);
        assert_eq!(s.priority(t + 4*S, true).unwrap()[7], 6);
        s.source(&IDLE, t + 5*S);
        assert!(s.priority(t + 5*S, true).is_none());
    }

    #[test]
    fn first_video_during_preconnect_can_claim_after_phone_media_report() {
        let t = Instant::now();
        let mut s = Session { preconnected: true, armed: true, ..Session::default() };
        s.source(&PHONE, t);
        s.hosts(&TABLE, &[PC], t);
        assert_eq!(s.tick(t, true, true, false, true), Wait);
        assert_eq!(s.tick(t + Duration::from_millis(120), true, true, false, true), Claim);
        assert_eq!(s.tick(t + S, true, true, false, true), Wait);
    }

    #[test]
    fn silent_join_cannot_claim_during_phone_call() {
        let t = Instant::now();
        let mut s = Session { preconnected: true, armed: true, ..Session::default() };
        let mut call = PHONE;
        call[12] = 1;
        s.source(&call, t);
        assert_eq!(s.hosts(&TABLE, &[PC], t).unwrap()[7], 12);
        for i in 0..8 {
            assert_ne!(s.tick(t + i*S, i >= 4, i >= 4, false, true), Claim);
        }
    }

    #[test]
    fn ipc_defaults_and_command_match_ui() {
        assert!(!crate::Snapshot::default().experimental_routing);
        let line = r#"{"cmd":"set_experimental_routing","enabled":true}"#;
        assert!(matches!(
            crate::from_line(line),
            Some(crate::Command::SetExperimentalRouting { enabled: true })
        ));
    }

    #[test]
    fn exact_list_order_and_retry_budget() {
        let t = Instant::now();
        let mut s = Session::default();
        let mut h = TABLE;
        assert_eq!(
            s.hosts(&h, &[PC], t).unwrap(),
            [4, 0, 4, 0, 20, 0, 2, 6, 5, 4, 3, 2, 1, 12, 11, 10, 9, 8, 7]
        );
        assert!(s.hosts(&h, &[PC], t + S).is_none());
        assert!(s.hosts(&h, &[PC], t + 2 * S).is_some());
        h[16] = 3;
        assert!(s.hosts(&h, &[PC], t + 5 * S).is_none());
        h[16] = 0;
        assert_eq!(
            s.hosts(&h, &[PC], t + 6 * S).unwrap()[7..],
            [12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1]
        );
        for i in 1..20 {
            s.hosts(&h, &[PC], t + (6 + i * 2) * S);
        }
        assert_eq!(s.lists, 8);
        assert!(s.hosts(&h, &[PC], t + 50 * S).is_none());
    }

    #[test]
    fn phone_first_table_follows_local_audio_and_keeps_order_on_pause() {
        let t = Instant::now();
        let mut s = Session::default();
        let mut table = TABLE;
        table[16] = 1;
        table[24] = 7;
        assert_eq!(s.hosts(&table, &[PC], t).unwrap()[7], 12);
        s.source(&[4, 0, 4, 0, 14, 0, 6, 5, 4, 3, 2, 1, 2], t + S);
        assert_eq!(s.priority(t + S, true).unwrap()[7], 6);
        s.source(&IDLE, t + 2 * S);
        assert!(s.priority(t + 2 * S, true).is_none());
        s.source(&PHONE, t + 3 * S);
        assert_eq!(s.priority(t + 3 * S, true).unwrap()[7], 12);
    }

    #[test]
    fn missing_radio_connecting_peer_and_truncated_packets_do_nothing() {
        let t = Instant::now();
        let mut s = Session::default();
        for n in 0..TABLE.len() {
            assert!(s.hosts(&TABLE[..n], &[PC], t).is_none());
        }
        assert!(s.hosts(&TABLE, &[], t).is_none());
        let mut h = TABLE;
        h[23] = 1;
        assert!(s.hosts(&h, &[PC], t).is_none());
        assert!(!s.remote());
        assert_eq!(s.tick(t + 4 * S, true, true, false, true), Wait);
        s.hosts(&TABLE, &[PC], t + 4 * S);
        assert!(!s.remote());
        let mut other = PHONE;
        other[6] = 21;
        s.source(&other, t + 5 * S);
        assert!(!s.remote());
    }

    #[test]
    fn pending_host_requires_matching_audio_source() {
        let t = Instant::now();
        let mut s = Session::default();
        let mut h = TABLE;
        h[23] = 1;
        assert!(!s.has_peer());
        assert!(s.hosts(&h, &[PC], t).is_none());
        assert!(s.has_peer());
        assert!(!s.confirmed);
        let mut unknown = PHONE;
        unknown[7] = 42;
        s.source(&unknown, t);
        assert!(!s.confirmed);
        s.source(&PHONE, t);
        assert!(s.remote());
        assert_eq!(s.tick(t + 3 * S, true, true, false, true), Pause(t));
        assert!(s.hosts(&h, &[PC], t + 4 * S).is_none());
        assert!(s.hosts(&TABLE, &[PC], t + 5 * S).is_some());
    }

    #[test]
    fn early_source_is_accepted_only_after_confirmation() {
        let t = Instant::now();
        let mut s = Session::default();
        s.source(&PHONE, t);
        s.hosts(&TABLE, &[PC], t + S);
        assert!(s.remote());
        let mut h = TABLE;
        h[23] = 0;
        s.hosts(&h, &[PC], t + 2 * S);
        assert!(!s.remote());
        assert_eq!(s.tick(t + 5 * S, true, true, false, true), Wait);
    }

    #[test]
    fn notification_and_local_mic_do_not_pause() {
        let t = Instant::now();
        let mut s = shared(t);
        s.source(&PHONE, t);
        assert_eq!(
            s.tick(t + Duration::from_millis(120), true, true, false, true),
            Wait
        );
        s.source(&IDLE, t + Duration::from_millis(180));
        assert_eq!(s.tick(t + 4 * S, true, true, false, true), Wait);
        s.source(&PHONE, t + 5 * S);
        assert_eq!(s.tick(t + 8 * S, true, true, true, true), Wait);
    }

    #[test]
    fn pause_once_ignore_gap_then_resume_once() {
        let t = Instant::now();
        let mut s = shared(t);
        s.source(&PHONE, t);
        s.source(&PHONE, t + 2 * S);
        assert_eq!(s.tick(t + 3 * S, true, true, false, true), Pause(t));
        assert_eq!(s.tick(t + 4 * S, true, true, false, true), Wait);
        s.source(&IDLE, t + 5 * S);
        assert_eq!(s.tick(t + 6 * S, false, false, false, true), Wait);
        s.source(&PHONE, t + 6 * S);
        assert_eq!(s.tick(t + 8 * S, false, false, false, true), Wait);
        s.source(&IDLE, t + 9 * S);
        assert_eq!(s.tick(t + 11 * S, false, false, false, true), Resume(t));
        assert_eq!(s.tick(t + 12 * S, false, false, false, true), Wait);
    }

    #[test]
    fn long_call_resumes_but_long_media_does_not() {
        for call in [false, true] {
            let t = Instant::now();
            let mut s = shared(t);
            let mut p = PHONE;
            if call {
                p[12] = 1;
            }
            s.source(&p, t);
            s.source(&PHONE, t + S);
            assert_eq!(s.tick(t + 3 * S, true, true, false, true), Pause(t));
            s.source(&IDLE, t + 60 * S);
            assert_eq!(
                s.tick(t + 62 * S, false, false, false, true),
                if call { Resume(t) } else { Wait }
            );
        }
    }

    #[test]
    fn new_play_claims_once_unless_call_or_disabled() {
        for (kind, pull, expected) in [(2, true, Claim), (1, true, Wait), (2, false, Wait)] {
            let t = Instant::now();
            let mut s = shared(t);
            let mut p = PHONE;
            p[12] = kind;
            s.source(&p, t);
            for _ in 0..4 {
                assert_eq!(s.tick(t, false, false, false, pull), Wait);
            }
            assert_eq!(s.tick(t + 2 * S, true, true, false, pull), Wait);
            assert_eq!(s.tick(t + 2 * S, true, true, false, pull), expected);
            assert_eq!(s.tick(t + 2 * S, true, true, false, pull), Wait);
        }
    }

    #[test]
    fn issue04a_host_table_downgrade_02_01_clears_confirmation_until_reconfirmed() {
        let t = Instant::now();
        let mut s = shared(t);
        s.source(&IDLE, t);
        // Downgrade the same pair from 02/02 to 02/01.
        let mut degraded = TABLE;
        degraded[23] = 1; // peer status 02 -> 01
        assert!(s.hosts(&degraded, &[PC], t + S).is_none());
        // Even after silence + new playback, PC must NOT claim without dual-host confirmation.
        for i in 1..=3 {
            assert_eq!(
                s.tick(t + S + Duration::from_millis(120 * i), false, false, false, true),
                Wait
            );
        }
        assert_eq!(s.tick(t + 2 * S, true, true, false, true), Wait);
        assert_eq!(
            s.tick(t + 2 * S + Duration::from_millis(120), true, true, false, true),
            Wait
        );
        // Once 02/02 returns, a fresh playback can claim normally.
        assert!(s.hosts(&TABLE, &[PC], t + 3 * S).is_some());
        for i in 1..=3 {
            assert_eq!(
                s.tick(t + 3 * S + Duration::from_millis(120 * i), false, false, false, true),
                Wait
            );
        }
        assert_eq!(s.tick(t + 4 * S, true, true, false, true), Wait);
        assert_eq!(
            s.tick(t + 4 * S + Duration::from_millis(120), true, true, false, true),
            Claim
        );
    }

    #[test]
    fn issue04b_phone_starting_between_game_samples_disarms_continuous_game() {
        let t = Instant::now();
        let mut s = shared(t);
        s.in_case();
        // Continuous game produces audible sample #1.
        assert_eq!(s.tick(t, true, false, false, true), Wait);
        // Phone starts playing media right between sample #1 and sample #2.
        s.source(&PHONE, t + Duration::from_millis(60));
        // Sample #2 of the ongoing game must NOT steal playback from the phone.
        assert_eq!(s.tick(t + Duration::from_millis(120), true, false, false, true), Wait);
        assert_eq!(s.tick(t + Duration::from_millis(240), true, false, false, true), Wait);
        // After real PC silence (3 ticks), a genuinely new PC play can claim back.
        for i in 3..=5 {
            assert_eq!(
                s.tick(t + Duration::from_millis(120 * i), false, false, false, true),
                Wait
            );
        }
        assert_eq!(s.tick(t + S, true, true, false, true), Wait);
        assert_eq!(
            s.tick(t + S + Duration::from_millis(120), true, true, false, true),
            Claim
        );

        // Phone call keeps priority even after PC silence + new play.
        let mut call = PHONE;
        call[12] = 1;
        s.source(&call, t + 2 * S);
        for i in 1..=3 {
            assert_eq!(
                s.tick(t + 2 * S + Duration::from_millis(120 * i), false, false, false, true),
                Wait
            );
        }
        assert_eq!(s.tick(t + 3 * S, true, true, false, true), Wait);
        assert_eq!(
            s.tick(t + 3 * S + Duration::from_millis(120), true, true, false, true),
            Wait
        );
    }

    #[test]
    fn issue04c_phone_idle_after_host_table_downgrade_revokes_stale_confirmation() {
        let t = Instant::now();
        let at = |ms: u64| t + Duration::from_millis(ms);
        let mut s = shared(t);
        // Phone media takes the stream while the table still reads 02/02.
        s.source(&PHONE, at(0));
        assert!(s.remote());
        // The same pair now reads 02/01 while the phone is still playing.
        // Keep the confirmation so the PC player is still paused and held.
        let mut degraded = TABLE;
        degraded[23] = 1;
        assert!(s.hosts(&degraded, &[PC], at(1000)).is_none());
        assert!(s.confirmed);
        assert_eq!(s.tick(at(1000), true, true, false, true), Pause(t));
        // Phone goes Idle. Nothing restored 02/02, so the stale confirmation
        // must not survive into the next local playback.
        s.source(&IDLE, at(2000));
        assert!(!s.confirmed);
        // Player recovery does not depend on that confirmation.
        assert_eq!(s.tick(at(3000), false, false, false, true), Wait);
        assert_eq!(s.tick(at(4000), false, false, false, true), Resume(t));
        // Three silent samples re-arm the switch. A fresh PC playback while
        // the only table evidence is 02/01 must never send a Claim.
        for i in 0..3 {
            assert_eq!(
                s.tick(at(4000 + 120 * (i + 1)), false, false, false, true),
                Wait
            );
        }
        for i in 0..10 {
            assert_eq!(s.tick(at(5000 + 120 * i), true, true, false, true), Wait);
        }
        // Clear the audible streak so the restored switch re-arms normally.
        for i in 0..3 {
            assert_eq!(s.tick(at(6200 + 120 * i), false, false, false, true), Wait);
        }
        // Once a real 02/02 table returns, a genuinely new playback can claim.
        assert!(s.hosts(&TABLE, &[PC], at(7000)).is_some());
        assert_eq!(s.tick(at(7120), true, true, false, true), Wait);
        assert_eq!(s.tick(at(7240), true, true, false, true), Claim);
    }

    #[test]
    fn issue04c_call_end_after_host_table_downgrade_keeps_protection_without_claim() {
        let t = Instant::now();
        let at = |ms: u64| t + Duration::from_millis(ms);
        let mut s = shared(t);
        let mut call = PHONE;
        call[12] = 1;
        s.source(&call, at(0));
        let mut degraded = TABLE;
        degraded[23] = 1;
        assert!(s.hosts(&degraded, &[PC], at(1000)).is_none());
        assert!(s.confirmed);
        assert_eq!(s.tick(at(1000), true, true, false, true), Pause(t));
        // Re-arm the switch: a call at 02/01 must still suppress Claims.
        for i in 0..3 {
            assert_eq!(
                s.tick(at(1000 + 120 * (i + 1)), false, false, false, true),
                Wait
            );
        }
        for i in 0..4 {
            let a = s.tick(at(1500 + 120 * i), true, true, false, true);
            assert!(!matches!(a, Claim), "a 02/01 call must suppress Claim, got {a:?}");
        }
        // The call ends long after the takeover; the paused player still returns.
        s.source(&IDLE, at(60_000));
        assert!(!s.confirmed);
        assert_eq!(s.tick(at(62_000), false, false, false, true), Resume(t));
        // Re-armed silence plus a new local playback must not claim either.
        for i in 0..3 {
            assert_eq!(
                s.tick(at(62_120 + 120 * i), false, false, false, true),
                Wait
            );
        }
        for i in 0..10 {
            assert_eq!(s.tick(at(63_000 + 120 * i), true, true, false, true), Wait);
        }
    }
}
