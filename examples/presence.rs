//! Offline, deterministic interest experiment. All distances are in centimetres.
#![forbid(unsafe_code)]

#[path = "presence/queue.rs"]
mod queue;

use shoreline::{Action, Edit, Receipt, Refusal, Shoreline, Visitor};
use std::time::Instant;

const VISITORS: [Visitor; 4] = [
    Visitor::Builder,
    Visitor::Operator,
    Visitor::Observer,
    Visitor::Observer,
];
const OPERATOR: usize = 1;
const MARKERS: usize = 128;
const OBJECTS: usize = MARKERS + VISITORS.len();
const TICKS: u16 = 600;
const RECONNECT: u16 = 300;
const ENTER: i32 = 1_000;
const EXIT: i32 = 1_200;
type Point = (i32, i32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Policy {
    Full,
    Radius,
    Watched,
}

fn positions(tick: u16, dense: bool) -> [Point; OBJECTS] {
    let t = i32::from(tick);
    // Ride the path from the dock via the shelter to the ridge and back.
    let walk = |offset: i32| 30_000 - ((t + offset) % 600 - 300_i32).abs() * 100;
    let jitter = if t % 2 == 0 { 5 } else { -5 };
    std::array::from_fn(|id| {
        let i = id as i32;
        let x = match id {
            0 => 0, // Restricted marker at the dock
            1 => ENTER - jitter,
            2..MARKERS => (i % 32) * 1_000 + (t + i * 17) % 200 - 100,
            MARKERS => jitter,
            _ => walk([0, 0, 100, 400][id - MARKERS]),
        };
        let z = (t + i * 31) % 200 - 100;
        if dense { (x / 100, z) } else { (x, z) }
    })
}

fn distance_squared(a: Point, b: Point) -> i32 {
    (a.0 - b.0).pow(2) + (a.1 - b.1).pow(2)
}

fn visible(policy: Policy, retained: bool, here: Point, there: Point) -> bool {
    let radius = if policy == Policy::Watched && retained {
        EXIT
    } else {
        ENTER
    };
    policy == Policy::Full || distance_squared(here, there) <= radius * radius
}

#[derive(Default, Debug, PartialEq, Eq)]
struct Traffic {
    pose_bytes: usize,
    control_bytes: usize,
    enters: usize,
    exits: usize,
    watch_misses: usize,
    receipts: Vec<Result<Receipt, Refusal>>,
}

struct Client {
    subscribed: [bool; OBJECTS],
    received: [Option<Point>; OBJECTS],
    signal_revision: Option<u64>,
    stats: Traffic,
}

impl Default for Client {
    fn default() -> Self {
        Self {
            subscribed: [false; OBJECTS],
            received: [None; OBJECTS],
            signal_revision: None,
            stats: Traffic::default(),
        }
    }
}

impl Client {
    fn connect(&mut self, policy: Policy, id: usize) {
        self.subscribed.fill(false);
        self.received.fill(None);
        self.signal_revision = None;
        self.stats.control_bytes += format!("subscribe {policy:?} {id}\n").len();
        if policy == Policy::Watched && id == OPERATOR {
            self.stats.control_bytes += b"watch dock/signal\n".len();
        }
    }

    // This separate transcript is never suppressed by distance or a watch.
    fn edit(&mut self, world: &mut Shoreline, actor: Visitor, edit: Edit) {
        let result = world.commit(actor, edit);
        self.stats.control_bytes += format!("{actor:?} {edit:?}\n{result:?}\n").len();
        self.stats.receipts.push(result);
    }

    fn signal(&mut self, world: &Shoreline, policy: Policy, id: usize, here: Point) {
        let view = world.signal(VISITORS[id]).unwrap();
        let watching = id == OPERATOR && policy == Policy::Watched;
        let revision = view.current.revision;
        if watching || visible(policy, self.signal_revision.is_some(), here, (100, 300)) {
            if self.signal_revision != Some(revision) {
                self.stats.control_bytes += view.json().len() + 1;
                self.signal_revision = Some(revision);
            }
        } else if self.signal_revision.take().is_some() {
            self.stats.control_bytes += b"exit dock/signal\n".len();
        }
        if id == OPERATOR && self.signal_revision != Some(revision) {
            self.stats.watch_misses += 1;
        }
    }

    fn update(&mut self, policy: Policy, tick: u16, id: usize, points: &[Point; OBJECTS]) {
        let here = points[MARKERS + id];
        let mut frame = Vec::with_capacity(2 + 10 * OBJECTS);
        frame.extend(tick.to_le_bytes());
        for (key, &point) in points.iter().enumerate() {
            let permitted =
                key != MARKERS + id && (key != 0 || (id == 0 && !(200..260).contains(&tick)));
            let retained = self.subscribed[key];
            let send = permitted && visible(policy, retained, here, point);
            if send {
                frame.extend([if retained { 1 } else { 2 }, key as u8]);
                frame.extend(point.0.to_le_bytes());
                frame.extend(point.1.to_le_bytes());
            } else if retained {
                frame.extend([0, key as u8]);
            }
            self.subscribed[key] = send;
        }
        self.stats.pose_bytes += frame.len();
        let previous = self.received.map(|point| point.is_some());
        self.receive(tick, &frame);
        self.check_projection(policy, tick, id, points, previous);
    }

    // Only read frames produced directly above. No externally supplied bytes.
    fn receive(&mut self, tick: u16, frame: &[u8]) {
        assert_eq!(frame[..2], tick.to_le_bytes());
        let mut data = &frame[2..];
        while !data.is_empty() {
            let kind = data[0];
            let slot = &mut self.received[usize::from(data[1])];
            data = &data[2..];
            if kind == 0 {
                assert!(slot.take().is_some());
                self.stats.exits += 1;
            } else {
                assert_eq!(kind, if slot.is_some() { 1 } else { 2 });
                self.stats.enters += usize::from(kind == 2);
                *slot = Some((
                    i32::from_le_bytes(data[..4].try_into().unwrap()),
                    i32::from_le_bytes(data[4..8].try_into().unwrap()),
                ));
                data = &data[8..];
            }
        }
    }

    // Full-world oracle independent of sender membership and distance arithmetic.
    fn check_projection(
        &self,
        policy: Policy,
        tick: u16,
        id: usize,
        points: &[Point; OBJECTS],
        previous: [bool; OBJECTS],
    ) {
        let (x, z) = points[MARKERS + id];
        for (key, &(px, pz)) in points.iter().enumerate() {
            let forbidden =
                key == MARKERS + id || (key == 0 && (id != 0 || (200..=259).contains(&tick)));
            let distance = f64::from(px - x).hypot(f64::from(pz - z));
            let required = policy == Policy::Full
                || distance <= f64::from(ENTER)
                || (previous[key] && policy == Policy::Watched && distance <= f64::from(EXIT));
            assert_eq!(
                self.received[key],
                (required && !forbidden).then_some((px, pz)),
                "projection mismatch at tick {tick}, visitor {id}, object {key}"
            );
        }
    }
}

fn replay(policy: Policy, dense: bool) -> ([Traffic; 4], Receipt) {
    trace(policy, dense, None, |_, _, _| {})
}

fn trace(
    policy: Policy,
    dense: bool,
    stop_tick: Option<u16>,
    mut observe: impl FnMut(u16, usize, &[Option<Point>; OBJECTS]),
) -> ([Traffic; 4], Receipt) {
    let mut clients = [(); 4].map(|_| Client::default());
    let mut world = Shoreline::default();
    let toggle = Edit {
        id: 7,
        expected: 1,
        action: Action::Toggle,
    };
    for tick in 0..TICKS {
        let mut points = positions(tick, dense);
        if let Some(stop) = stop_tick
            && tick > stop
        {
            points[1] = positions(stop, dense)[1];
        }
        // Reconnect before the toggle. Its retry on the next tick is idempotent.
        if tick == 0 {
            for (id, client) in clients.iter_mut().enumerate() {
                client.connect(policy, id);
            }
        } else if tick == RECONNECT {
            clients[OPERATOR].connect(policy, OPERATOR);
        }
        let before = world.current();
        match tick {
            0 => clients[0].edit(
                &mut world,
                Visitor::Builder,
                Edit {
                    id: 1,
                    expected: 0,
                    action: Action::Place,
                },
            ),
            299 => clients[2].edit(&mut world, Visitor::Observer, toggle),
            RECONNECT | 301 => clients[OPERATOR].edit(&mut world, Visitor::Operator, toggle),
            302 => clients[0].edit(&mut world, Visitor::Builder, Edit { id: 8, ..toggle }),
            _ => {}
        }
        let current = world.current().unwrap();
        for (id, client) in clients.iter_mut().enumerate() {
            if before != Some(current) {
                client.stats.control_bytes += format!("revision {}\n", current.revision).len();
            }
            client.signal(&world, policy, id, points[MARKERS + id]);
            client.update(policy, tick, id, &points);
            observe(tick, id, &client.received);
        }
    }
    (clients.map(|c| c.stats), world.current().unwrap())
}

fn main() {
    match std::env::args().nth(1).as_deref() {
        Some("--queues") => return queue::compare(),
        Some("--repair") => return queue::compare_repair(),
        _ => {}
    }
    println!(
        "dense,policy,visitor,pose_bytes,control_bytes,total_bytes,enters,exits,watch_miss_ticks"
    );
    for dense in [false, true] {
        for policy in [Policy::Full, Policy::Radius, Policy::Watched] {
            let start = Instant::now();
            let (stats, _) = replay(policy, dense);
            eprintln!("dense={dense} {policy:?} replay {:?}", start.elapsed());
            for (id, s) in stats.iter().enumerate() {
                println!(
                    "{dense},{policy:?},{id},{},{},{},{},{},{}",
                    s.pose_bytes,
                    s.control_bytes,
                    s.pose_bytes + s.control_bytes,
                    s.enters,
                    s.exits,
                    s.watch_misses
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_receipts_after_retry_and_reconnect_in_both_populations() {
        for dense in [false, true] {
            let (full, final_signal) = replay(Policy::Full, dense);
            assert_eq!(final_signal.revision, 2);
            assert!(final_signal.lit);
            assert_eq!(final_signal.author, Visitor::Operator);
            assert_eq!(full[0].receipts[1], Err(Refusal::Conflict));
            assert_eq!(full[1].receipts, [Ok(final_signal); 2]);
            assert_eq!(full[2].receipts, [Err(Refusal::Forbidden)]);
            assert_eq!(full[1].watch_misses, 0);

            let (radius, plain_signal) = replay(Policy::Radius, dense);
            let (watched, watched_signal) = replay(Policy::Watched, dense);
            assert_eq!(plain_signal, final_signal);
            assert_eq!(watched_signal, final_signal);
            assert_eq!(watched[1].watch_misses, 0);
            for id in 0..VISITORS.len() {
                for variant in [&radius[id], &watched[id]] {
                    assert_eq!(variant.receipts, full[id].receipts);
                    if dense {
                        assert_eq!(variant.pose_bytes, full[id].pose_bytes);
                    } else {
                        assert!(variant.pose_bytes * 10 <= full[id].pose_bytes);
                    }
                }
            }
            if !dense {
                assert!(radius[1].watch_misses > 0);
                assert!(watched[0].exits < radius[0].exits);
            }
        }
    }

    #[test]
    fn reconnect_forgets_pose_and_signal_before_resubscribing() {
        let mut client = Client::default();
        let mut points = [(0, 0); OBJECTS];
        client.connect(Policy::Watched, OPERATOR);
        client.update(Policy::Watched, 298, OPERATOR, &points);
        client.signal_revision = Some(1);
        points[1] = (EXIT, 0);
        client.update(Policy::Watched, 299, OPERATOR, &points);
        assert_eq!(client.received[1], Some(points[1]));
        client.connect(Policy::Watched, OPERATOR);
        assert!(client.signal_revision.is_none());
        assert!(client.received.iter().all(Option::is_none));
        assert!(!client.subscribed.contains(&true));
        client.update(Policy::Watched, RECONNECT, OPERATOR, &points);
        assert_eq!(client.received[1], None);
        assert_eq!(client.received[2], Some(points[2]));
    }

    #[test]
    fn hysteresis_retains_only_previously_seen_and_still_permitted_poses() {
        let mut client = Client::default();
        let mut points = [(0, 0); OBJECTS];
        for (tick, x, seen) in [
            (197, ENTER + 1, false),
            (198, ENTER, true),
            (199, EXIT, true),
            (200, ENTER, false),
            (260, EXIT, false),
            (261, ENTER, true),
            (262, EXIT + 1, false),
        ] {
            points[0] = (x, 0);
            client.update(Policy::Watched, tick, 0, &points);
            assert_eq!(client.received[0], seen.then_some((x, 0)));
        }
        let mut observer = Client::default();
        points[0] = (0, 0);
        observer.update(Policy::Full, 0, 2, &points);
        assert_eq!(observer.received[0], None);
    }
}
