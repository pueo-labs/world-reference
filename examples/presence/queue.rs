//! In-memory service comparison against the checked, immediate Watched projection.
use super::{OBJECTS, OPERATOR, Point, Policy, RECONNECT, TICKS, trace};
use std::collections::VecDeque;

pub(super) const STOP: u16 = 400;
const STOP_PHASES: [u16; 5] = [400, 405, 410, 415, 419];
const RETRY_OFFSETS: [u16; 3] = [2, 6, 14];
const REFRESH_PERIOD: u16 = 20;
const SLOW_REFRESH_PERIOD: u16 = 100;
const PACKET_POSES: usize = 8; // 112 pose bytes max per split packet
const POSE: usize = 14; // id, session, generation, tick, x and z
const MEMBERSHIP: usize = 5; // enter/exit, id, session and generation
const LIMIT: usize = OBJECTS * 24;
const RESUME: [u16; 2] = [210, 310];
const WINDOW: u16 = 80;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Immediate,
    Fifo,
    Latest,
    Refresh,
    Retry,
    RetryRefresh,
}

#[derive(Clone, Copy, Debug)]
struct Scenario {
    stop_tick: u16,
    drop_repairs: usize,
    packet_poses: Option<usize>,
}

impl Scenario {
    const BASELINE: Self = Self {
        stop_tick: STOP,
        drop_repairs: 0,
        packet_poses: None,
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Pose {
    id: usize,
    session: u8,
    generation: u16,
    tick: u16,
    point: Point,
}

#[derive(Default)]
struct Slot {
    generation: u16,
    expected: Option<Point>,
    received: Option<Pose>,
    acknowledged: bool,
    last_change: Option<u16>,
}

#[derive(Debug, PartialEq, Eq)]
struct Stats {
    demand: usize,
    sent: usize,
    controls: usize,
    window_bytes: usize,
    stale: usize,
    recovered: [Option<u16>; 2],
    ages: [usize; TICKS as usize + 1],
    peak: usize,
    replaced: usize,
    discarded: usize,
    lost: usize,
    rejected: usize,
    remaining: usize,
    final_stale: usize,
    packets_sent: usize,
    packets_lost: usize,
    peak_packets_per_tick: usize,
    repair_ticks: Option<u16>,
}

impl Stats {
    fn all_stale(&self) -> usize {
        self.ages[3..].iter().sum()
    }

    fn percentile(&self, p: usize) -> usize {
        let count = self.ages.iter().sum::<usize>();
        let mut total = 0;
        self.ages
            .iter()
            .position(|n| {
                total += n;
                total * 100 >= count * p
            })
            .unwrap()
    }
}

struct Link {
    mode: Mode,
    scenario: Scenario,
    session: u8,
    slots: [Slot; OBJECTS],
    pending: VecDeque<Pose>,
    delayed: Option<Pose>,
    stats: Stats,
    rate: usize,
    credit: usize,
    repair_drops_left: usize,
}

impl Link {
    #[cfg(test)]
    fn new(mode: Mode, demand: usize) -> Self {
        Self::with_scenario(mode, demand, Scenario::BASELINE)
    }

    fn with_scenario(mode: Mode, demand: usize, scenario: Scenario) -> Self {
        Self {
            mode,
            scenario,
            session: 0,
            slots: std::array::from_fn(|_| Slot::default()),
            pending: VecDeque::new(),
            delayed: None,
            // Fixed point in units of 1 / (10 * TICKS) byte.
            rate: 11 * demand,
            credit: 0,
            repair_drops_left: scenario.drop_repairs,
            stats: Stats {
                demand: 0,
                sent: 0,
                controls: 0,
                window_bytes: 0,
                stale: 0,
                recovered: [None; 2],
                ages: [0; TICKS as usize + 1],
                peak: 0,
                replaced: 0,
                discarded: 0,
                lost: 0,
                rejected: 0,
                remaining: 0,
                final_stale: 0,
                packets_sent: 0,
                packets_lost: 0,
                peak_packets_per_tick: 0,
                repair_ticks: None,
            },
        }
    }

    fn enqueue(&mut self, pose: Pose) {
        self.stats.demand += POSE;
        if self.mode != Mode::Fifo {
            // Replacing in place preserves the object's turn under load.
            if let Some(old) = self.pending.iter_mut().find(|old| old.id == pose.id) {
                *old = pose;
                self.stats.replaced += 1;
                return;
            }
        }
        if self.pending.len() == LIMIT {
            self.pending.pop_front();
            self.stats.discarded += 1;
        }
        self.pending.push_back(pose);
        self.stats.peak = self.stats.peak.max(self.pending.len() * POSE);
    }

    fn accept(&mut self, pose: Pose) -> bool {
        let slot = &mut self.slots[pose.id];
        if pose.session != self.session
            || !slot.acknowledged
            || pose.generation != slot.generation
            || slot.received.is_some_and(|old| old.tick >= pose.tick)
        {
            self.stats.rejected += 1;
            return false;
        }
        slot.received = Some(pose);
        true
    }

    fn project(&mut self, tick: u16, visitor: usize, view: &[Option<Point>; OBJECTS]) {
        if tick == RECONNECT && visitor == OPERATOR {
            self.session += 1;
            self.stats.discarded += self.pending.len();
            self.pending.clear();
            self.slots = std::array::from_fn(|_| Slot::default());
        }
        for (id, &point) in view.iter().enumerate() {
            let slot = &mut self.slots[id];
            let changed = point != slot.expected;
            if point.is_some() != slot.expected.is_some() {
                self.stats.controls += MEMBERSHIP;
                slot.generation += 1;
                slot.received = None;
                slot.acknowledged = point.is_some();
                if point.is_none() {
                    let before = self.pending.len();
                    self.pending.retain(|p| p.id != id);
                    self.stats.discarded += before - self.pending.len();
                } else if self.mode != Mode::Immediate && (visitor, tick, id) == (0, 260, 0) {
                    // Drop the first enter. Retransmit on the reliable lane next tick.
                    slot.acknowledged = false;
                    self.stats.lost += 1;
                }
            } else if point.is_some() && !slot.acknowledged {
                self.stats.controls += MEMBERSHIP;
                slot.acknowledged = true;
            }
            slot.expected = point;
            let Some(point) = point else {
                slot.last_change = None;
                continue;
            };
            if changed {
                slot.last_change = Some(tick);
            }
            let retry_due = matches!(self.mode, Mode::Retry | Mode::RetryRefresh)
                && !changed
                && slot
                    .last_change
                    .is_some_and(|c| RETRY_OFFSETS.contains(&(tick - c)));
            let refresh_due = match self.mode {
                Mode::Refresh => tick.is_multiple_of(REFRESH_PERIOD),
                Mode::RetryRefresh => tick.is_multiple_of(SLOW_REFRESH_PERIOD),
                _ => false,
            };
            if changed || retry_due || refresh_due {
                let pose = Pose {
                    id,
                    session: self.session,
                    generation: slot.generation,
                    tick,
                    point,
                };
                if self.mode != Mode::Immediate
                    && matches!((visitor, tick, id), (0, 199, 0) | (OPERATOR, 299, 30))
                {
                    self.delayed = Some(pose);
                }
                self.enqueue(pose);
            }
        }
    }

    fn deliver(&mut self, tick: u16, visitor: usize) {
        let price = POSE * 10 * usize::from(TICKS);
        self.credit = (self.credit + self.rate).min(2 * self.rate);
        if self.mode != Mode::Immediate && RESUME.iter().any(|&t| (t - 20..t).contains(&tick)) {
            return;
        }
        let mut drained = Vec::new();
        while self.mode == Mode::Immediate || self.credit >= price {
            let Some(pose) = self.pending.pop_front() else {
                break;
            };
            if self.mode != Mode::Immediate {
                self.credit -= price;
            }
            self.stats.sent += POSE;
            drained.push(pose);
        }
        if drained.is_empty() {
            return;
        }
        let chunk_size = self.scenario.packet_poses.unwrap_or(drained.len());
        let mut packets_this_tick = 0;
        for packet in drained.chunks(chunk_size) {
            packets_this_tick += 1;
            self.stats.packets_sent += 1;
            if self.scenario.packet_poses.is_some() && self.mode != Mode::Immediate && visitor == 0
            {
                let has_stop = packet
                    .iter()
                    .any(|p| p.id == 1 && p.tick == self.scenario.stop_tick);
                let has_repair = packet
                    .iter()
                    .any(|p| p.id == 1 && p.tick > self.scenario.stop_tick);
                if has_stop {
                    self.stats.lost += packet.len();
                    self.stats.packets_lost += 1;
                    continue;
                }
                if has_repair && self.repair_drops_left > 0 {
                    self.repair_drops_left -= 1;
                    self.stats.lost += packet.len();
                    self.stats.packets_lost += 1;
                    continue;
                }
            }
            for &pose in packet {
                if self.scenario.packet_poses.is_none()
                    && self.mode != Mode::Immediate
                    && (visitor, pose.tick, pose.id) == (0, self.scenario.stop_tick, 1)
                {
                    self.stats.lost += 1;
                    continue;
                }
                if self.accept(pose)
                    && self.mode != Mode::Immediate
                    && (visitor, pose.tick, pose.id) == (0, 10, 1)
                {
                    assert!(!self.accept(pose));
                }
            }
        }
        self.stats.peak_packets_per_tick = self.stats.peak_packets_per_tick.max(packets_this_tick);
    }

    fn step(&mut self, tick: u16, visitor: usize, view: &[Option<Point>; OBJECTS]) {
        let before = self.stats.sent;
        self.project(tick, visitor, view);
        self.deliver(tick, visitor);
        // Receiver-side fault injections carry no additional sender debit.
        if self.mode != Mode::Immediate
            && matches!((visitor, tick), (0, 200 | 261) | (OPERATOR, 310))
        {
            assert!(!self.accept(self.delayed.unwrap()));
        }
        let mut stale = 0;
        for slot in &self.slots {
            if slot.expected.is_none() || !slot.acknowledged {
                assert!(slot.received.is_none());
                continue;
            }
            let age = match slot.received {
                None => TICKS,
                Some(p) if Some(p.point) == slot.expected => 0,
                Some(p) => tick - p.tick,
            };
            self.stats.ages[usize::from(age)] += 1;
            stale += usize::from(age > 2);
            if self.mode == Mode::Immediate {
                assert_eq!(age, 0);
            }
        }
        self.stats.final_stale = stale;
        if visitor == 0 && tick > self.scenario.stop_tick && self.stats.repair_ticks.is_none() {
            let slot = &self.slots[1];
            if slot.expected.is_some()
                && slot
                    .received
                    .is_some_and(|p| Some(p.point) == slot.expected)
            {
                self.stats.repair_ticks = Some(tick - self.scenario.stop_tick);
            }
        }
        for (i, start) in RESUME.into_iter().enumerate() {
            if (start..start + WINDOW).contains(&tick) {
                self.stats.stale += stale;
                self.stats.window_bytes += self.stats.sent - before;
                if stale == 0 {
                    self.stats.recovered[i].get_or_insert(tick - start);
                }
            }
        }
    }
}

fn replay_queues(dense: bool, mode: Mode, demand: [usize; 4]) -> [Stats; 4] {
    replay_scenario(dense, mode, demand, Scenario::BASELINE)
}

fn replay_scenario(dense: bool, mode: Mode, demand: [usize; 4], scenario: Scenario) -> [Stats; 4] {
    let mut links = demand.map(|bytes| Link::with_scenario(mode, bytes, scenario));
    let (traffic, signal) = trace(
        Policy::Watched,
        dense,
        Some(scenario.stop_tick),
        |tick, visitor, view| links[visitor].step(tick, visitor, view),
    );
    assert!(signal.lit && signal.revision == 2);
    assert_eq!(traffic[0].receipts[1], Err(super::Refusal::Conflict));
    assert_eq!(traffic[1].receipts, [Ok(signal); 2]);
    assert_eq!(traffic[2].receipts, [Err(super::Refusal::Forbidden)]);
    for (link, client) in links.iter_mut().zip(traffic) {
        assert_eq!(client.watch_misses, 0);
        link.stats.controls += client.control_bytes;
        link.stats.remaining = link.pending.len();
        let s = &link.stats;
        assert_eq!(
            s.demand,
            s.sent + POSE * (s.replaced + s.discarded + s.remaining)
        );
    }
    links.map(|l| l.stats)
}

pub(super) fn compare_repair() {
    println!(
        "dense,drop_repairs,stop_tick,mode,repair_ticks,total_pose_bytes,extra_pose_bytes_vs_latest,total_packets,peak_packets_per_tick,packets_lost,final_stale"
    );
    for dense in [false, true] {
        for drop_repairs in [2usize, 3] {
            for stop_tick in STOP_PHASES {
                let scenario = Scenario {
                    stop_tick,
                    drop_repairs,
                    packet_poses: Some(PACKET_POSES),
                };
                let baseline = replay_scenario(dense, Mode::Immediate, [0; 4], scenario);
                let demand = baseline.each_ref().map(|s| s.sent);
                let latest = replay_scenario(dense, Mode::Latest, demand, scenario);
                let latest_bytes: usize = latest.iter().map(|s| s.sent).sum();
                for mode in [Mode::Latest, Mode::Refresh, Mode::Retry, Mode::RetryRefresh] {
                    let results = replay_scenario(dense, mode, demand, scenario);
                    let total_pose_bytes: usize = results.iter().map(|s| s.sent).sum();
                    let extra = total_pose_bytes as isize - latest_bytes as isize;
                    let total_packets: usize = results.iter().map(|s| s.packets_sent).sum();
                    let peak_packets: usize = results
                        .iter()
                        .map(|s| s.peak_packets_per_tick)
                        .max()
                        .unwrap_or(0);
                    let packets_lost: usize = results.iter().map(|s| s.packets_lost).sum();
                    let final_stale: usize = results.iter().map(|s| s.final_stale).sum();
                    let repair = results[0]
                        .repair_ticks
                        .map_or_else(|| "NA".to_string(), |t| t.to_string());
                    println!(
                        "{dense},{drop_repairs},{stop_tick},{mode:?},{repair},{total_pose_bytes},{extra},{total_packets},{peak_packets},{packets_lost},{final_stale}"
                    );
                }
            }
        }
    }
}

pub(super) fn compare() {
    println!(
        "dense,mode,visitor,pose_bytes,total_bytes,window_pose_bytes,window_stale,all_stale,recover_210,recover_310,p95,worst,peak_bytes,replaced,discarded,lost,rejected,remaining,final_stale"
    );
    for dense in [false, true] {
        let mut demand = [0; 4];
        for mode in [Mode::Immediate, Mode::Fifo, Mode::Latest, Mode::Refresh] {
            let results = replay_queues(dense, mode, demand);
            if mode == Mode::Immediate {
                demand = results.each_ref().map(|s| s.sent);
            }
            for (id, s) in results.iter().enumerate() {
                let [a, b] = s
                    .recovered
                    .map(|v| v.map_or_else(|| "NA".to_string(), |n| n.to_string()));
                println!(
                    "{dense},{mode:?},{id},{},{},{},{},{},{a},{b},{},{},{},{},{},{},{},{},{}",
                    s.sent,
                    s.sent + s.controls,
                    s.window_bytes,
                    s.stale,
                    s.all_stale(),
                    s.percentile(95),
                    s.percentile(100),
                    s.peak,
                    s.replaced,
                    s.discarded,
                    s.lost,
                    s.rejected,
                    s.remaining,
                    s.final_stale
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(id: usize, tick: u16) -> Pose {
        Pose {
            id,
            tick,
            point: (i32::from(tick), 0),
            session: 0,
            generation: 1,
        }
    }

    #[test]
    fn bounded_during_stall_and_replacement_preserves_turn() {
        let mut fifo = Link::new(Mode::Fifo, 0);
        let mut latest = Link::new(Mode::Latest, 0);
        for tick in 0..=24 {
            for id in 0..OBJECTS {
                fifo.enqueue(at(id, tick));
                latest.enqueue(at(id, tick));
            }
        }
        assert_eq!(fifo.stats.peak, LIMIT * POSE);
        assert_eq!(fifo.stats.discarded, OBJECTS);
        assert_eq!(fifo.pending.pop_front(), Some(at(0, 1)));
        assert_eq!(latest.stats.peak, OBJECTS * POSE);
        latest.enqueue(at(0, 25));
        assert_eq!(latest.pending.pop_front(), Some(at(0, 25)));
        latest.enqueue(at(0, 26));
        assert_eq!(latest.pending.pop_front(), Some(at(1, 24)));
    }

    #[test]
    fn newer_timestamp_cannot_override_withdrawal_reentry_or_session() {
        let mut link = Link::new(Mode::Latest, 0);
        let mut view = [None; OBJECTS];
        view[0] = Some((0, 0));
        link.project(0, OPERATOR, &view);
        assert!(link.accept(at(0, 1)));
        assert!(!link.accept(at(0, 1)));
        assert!(!link.accept(at(0, 0)));
        view[0] = None;
        link.project(2, OPERATOR, &view);
        assert!(!link.accept(at(0, 4)));
        assert!(link.pending.is_empty());
        view[0] = Some((3, 0));
        link.project(3, OPERATOR, &view);
        assert!(!link.accept(at(0, 4)));
        assert!(link.accept(Pose {
            generation: 3,
            ..at(0, 3)
        }));
        link.project(RECONNECT, OPERATOR, &view);
        assert!(link.slots[0].received.is_none());
        assert!(!link.accept(at(0, RECONNECT + 1)));
        assert!(link.accept(Pose {
            session: 1,
            ..at(0, RECONNECT)
        }));
    }

    #[test]
    fn missing_acknowledged_pose_is_stale_until_delivery() {
        let mut link = Link::new(Mode::Latest, 0);
        let mut view = [None; OBJECTS];
        view[0] = Some((1, 2));
        link.delayed = Some(at(0, 199));
        link.slots[0].generation = 2;
        link.step(260, 0, &view);
        assert!(!link.accept(Pose {
            generation: 3,
            ..at(0, 260)
        }));
        assert_eq!(link.stats.stale, 0);
        link.step(261, 0, &view);
        assert_eq!(link.stats.stale, 1);
        assert_eq!(link.stats.controls, 2 * MEMBERSHIP);
        assert_eq!(link.stats.percentile(95), TICKS as usize);
    }

    #[test]
    fn identical_pauses_and_loss_in_sparse_and_dense_replays() {
        for dense in [false, true] {
            let baseline = replay_queues(dense, Mode::Immediate, [0; 4]);
            let demand = baseline.each_ref().map(|s| s.sent);
            let fifo = replay_queues(dense, Mode::Fifo, demand);
            let latest = replay_queues(dense, Mode::Latest, demand);
            let refresh = replay_queues(dense, Mode::Refresh, demand);
            for id in 0..4 {
                assert_eq!(baseline[id].all_stale(), 0);
                assert!(fifo[id].stale > 0);
                for arm in [&fifo, &latest, &refresh] {
                    let s = &arm[id];
                    assert!(s.sent > 0 && s.sent * 10 <= demand[id] * 11);
                    assert_eq!(s.controls, fifo[id].controls);
                    assert_eq!(s.lost, if id == 0 { 2 } else { 0 });
                    assert!(s.peak <= LIMIT * POSE);
                    assert!(s.all_stale() > 0);
                }
                for arm in [&latest, &refresh] {
                    let s = &arm[id];
                    assert!(s.peak <= OBJECTS * POSE);
                    assert_eq!(s.recovered, [Some(0), Some(0)]);
                    assert_eq!(s.stale, 0);
                    assert!(s.window_bytes * 10 <= fifo[id].window_bytes * 11);
                }
                assert_eq!(refresh[id].final_stale, 0);
            }
            assert_eq!(fifo[0].final_stale, 1);
            assert_eq!(latest[0].final_stale, 1);
            assert!(refresh[0].all_stale() < latest[0].all_stale());
        }
    }

    #[test]
    fn repeated_loss_across_stop_phases_and_split_packets() {
        for dense in [false, true] {
            let mut worst_refresh = 0;
            let mut worst_retry = 0;
            let mut worst_hybrid = 0;
            for stop_tick in STOP_PHASES {
                let two_drops = Scenario {
                    stop_tick,
                    drop_repairs: 2,
                    packet_poses: Some(PACKET_POSES),
                };
                let baseline = replay_scenario(dense, Mode::Immediate, [0; 4], two_drops);
                let demand = baseline.each_ref().map(|s| s.sent);
                let latest = replay_scenario(dense, Mode::Latest, demand, two_drops);
                let refresh = replay_scenario(dense, Mode::Refresh, demand, two_drops);
                let retry = replay_scenario(dense, Mode::Retry, demand, two_drops);
                let hybrid = replay_scenario(dense, Mode::RetryRefresh, demand, two_drops);

                assert_eq!(latest[0].repair_ticks, None);
                assert_eq!(latest[0].final_stale, 1);
                let r_ticks = refresh[0].repair_ticks.unwrap();
                let t_ticks = retry[0].repair_ticks.unwrap();
                let h_ticks = hybrid[0].repair_ticks.unwrap();
                assert_eq!(t_ticks, RETRY_OFFSETS[2]);
                assert_eq!(h_ticks, RETRY_OFFSETS[2]);
                assert!(t_ticks < r_ticks);
                worst_refresh = worst_refresh.max(r_ticks);
                worst_retry = worst_retry.max(t_ticks);
                worst_hybrid = worst_hybrid.max(h_ticks);

                for arm in [&refresh, &retry, &hybrid] {
                    assert_eq!(arm[0].packets_lost, 3);
                    assert_eq!(arm[0].final_stale, 0);
                    assert!(arm[0].lost >= 3);
                }
                let sum = |arm: &[Stats; 4]| arm.iter().map(|s| s.sent).sum::<usize>();
                assert!(sum(&retry) < sum(&refresh));
                if dense {
                    assert!(sum(&hybrid) < sum(&refresh));
                    assert!(refresh[0].lost > 3); // whole 8-pose packets dropped
                }

                // Negative control: dropping three consecutive repair packets
                // exhausts Retry alone while Refresh and RetryRefresh still converge.
                let three_drops = Scenario {
                    drop_repairs: 3,
                    ..two_drops
                };
                let refresh3 = replay_scenario(dense, Mode::Refresh, demand, three_drops);
                let retry3 = replay_scenario(dense, Mode::Retry, demand, three_drops);
                let hybrid3 = replay_scenario(dense, Mode::RetryRefresh, demand, three_drops);
                assert_eq!(retry3[0].repair_ticks, None);
                assert_eq!(retry3[0].final_stale, 1);
                assert_eq!(refresh3[0].final_stale, 0);
                assert_eq!(hybrid3[0].final_stale, 0);
                assert!(refresh3[0].repair_ticks.unwrap() >= 61);
                assert!(hybrid3[0].repair_ticks.unwrap() >= 81);
            }
            assert_eq!(worst_refresh, 60);
            assert_eq!(worst_retry, 14);
            assert_eq!(worst_hybrid, 14);
        }
    }
}
