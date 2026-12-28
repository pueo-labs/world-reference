# Which pose should the visitor see after a pause?

[Issue #7](https://github.com/pueo-labs/world-reference/issues/7) asks whether
keeping only the latest pending position helps under a fixed delivery budget.
Run the [queue replay](../examples/presence/queue.rs) without a server or assets.

    cargo run --release --frozen --example presence -- --queues
    cargo test --frozen --example presence

## Result

Totals below cover four synthetic visitors. Each recovery window starts on
the first resumed tick and lasts 80 ticks, ending before the next pause or stop.
A stale object-tick is one required pose missing or more than two ticks
behind. The full run includes pauses and the separate lost-stop test.

| Trace | Queue | Stale in windows | Pose bytes in windows | Stale in full run | Total bytes | Stale at end |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Sparse | Immediate | 0 | 76,832 | 0 | 293,413 | 0 |
| Sparse | FIFO | 2,268 | 81,200 | 4,976 | 281,308 | 1 |
| Sparse | Latest | 0 | 76,832 | 1,440 | 274,238 | 1 |
| Sparse | Refresh | 0 | 76,832 | 1,260 | 274,392 | 0 |
| Dense | Immediate | 0 | 1,166,340 | 0 | 4,370,055 | 0 |
| Dense | FIFO | 81,412 | 1,296,176 | 146,009 | 4,289,490 | 1 |
| Dense | Latest | 0 | 1,166,340 | 18,944 | 4,078,440 | 1 |
| Dense | Refresh | 0 | 1,166,340 | 18,764 | 4,078,944 | 0 |

Latest and Refresh met the proposed tenfold reduction and byte ceiling
for each visitor in both recovery windows combined. All eight recoveries
per trace took zero extra ticks. The initial burst could carry the current
view. In the sparse FIFO run the operator needed 23 and 15 extra ticks.
The dock visitor never caught up inside either window. Across the full run
even Refresh fell short of tenfold because nothing moved through a paused
link. The window result alone would hide a failure.

Marker 1 stops at tick 400. Dropping its final update for the dock visitor
left FIFO and Latest wrong at tick 599. Refresh repaired it at tick 420 for
154 extra pose bytes across all sparse visitors over the full run, or 504
in the dense control. Choose Refresh for the next offline trial.

## How to reproduce the comparison

- Use the same 600 ticks, 128 markers, four visitors, Watched policy and
  independently checked [projection](PRESENCE.md). Only marker 1 stops.
  Immediate delivers every change without faults or throttling. Give each
  visitor 110% of their own Immediate mean pose bytes per tick, banking at
  most two ticks of credit. Keep that rate throughout the faulted runs.
  Accumulate credit during pauses at ticks 190 through 209 and 290 through
  309. Resume at 210 and 310.
- FIFO drops the oldest record beyond 3,168 pending poses per visitor.
  Latest replaces a pending absolute pose in place, retaining its turn.
  Refresh adds a full visible set every 20 ticks to Latest. Moving objects
  already queued for that tick need no extra copy. A withdrawal removes
  pending poses and clears the receiver. Reconnect starts a new session
  before resubscription and the signal edit.
- Membership and the original reliable edit and signal transcript bypass
  the pose budget equally in every arm. Lose the dock marker's new enter
  at tick 260 and resend at 261. Inject old copies after withdrawal, after
  reentry and after reconnect, plus a duplicate. Reject any mismatched
  session, absent membership, old generation or non-increasing tick.
  Pose ages and stale counts exclude members awaiting acknowledgment.
  The lost enter counts separately as a loss. All arms check refusals, retry receipts
  and the lit signal at revision 2.
- Charge 14 bytes per sent pose for one-byte ID and session, two-byte
  generation and tick and two signed 32-bit coordinates. Charge five per
  membership record for operation, ID, session and generation, including
  the resend. Receiver-side injections cost no extra sender bytes. Include
  the original build-dependent control transcript in totals. These are
  modeled payloads. No network headers, acknowledgments or allocator
  overhead are included.

CSV rows give per-visitor totals. Recovery counts extra ticks to the first
view with zero stale objects, with NA for no recovery in the window.
An exact coordinate match has age zero even for a stopped object. Otherwise
age is time since the last delivered sample. Missing poses sort last with
sentinel 600 in p95 and worst, never a measured 600-tick delay. Peak bytes
count pending pose payloads. Replaced counts superseded updates, discarded
counts overflow and invalidations, lost includes the enter and final pose,
rejected counts refused arrivals, and remaining counts unsent poses.

## Repeated loss, stop phase and split packets

Run the repeated-loss comparison across five stop phases (ticks 400, 405, 410,
415 and 419 across the 20-tick refresh cycle) while splitting each tick's burst
into packets of at most 8 poses (112 pose bytes) and dropping the whole packet
carrying marker 1's final update plus the next two or three consecutive repair
packets:

    cargo run --release --frozen --example presence -- --repair
    cargo test --frozen --example presence

Modes compared against Latest under the same 110% byte budget:

- Refresh emits the full visible set every 20 ticks.
- Retry re-emits only unchanged objects at +2, +6 and +14 ticks after their
  last coordinate change (zero extra traffic for continuously moving objects).
- RetryRefresh combines Retry (+2, +6, +14) with a slow 100-tick full refresh.

Totals across all five stop phases (all four visitors):

| Trace | Dropped repairs | Mode | Repair ticks (min..max) | Extra pose bytes vs Latest | Peak packets/tick | Final stale |
| --- | ---: | --- | --- | ---: | ---: | ---: |
| Sparse | 2 | Latest | NA | 0 | 2 | 1 |
| Sparse | 2 | Refresh | 41..60 | 154 | 2 | 0 |
| Sparse | 2 | Retry | 14..14 | 126 | 2 | 0 |
| Sparse | 2 | RetryRefresh | 14..14 | 154 | 2 | 0 |
| Dense | 2 | Latest | NA | 0 | 17 | 1 |
| Dense | 2 | Refresh | 41..60 | 504 | 17 | 0 |
| Dense | 2 | Retry | 14..14 | 168 | 17 | 0 |
| Dense | 2 | RetryRefresh | 14..14 | 224 | 17 | 0 |
| Sparse | 3 | Refresh | 61..80 | 154 | 2 | 0 |
| Sparse | 3 | Retry | NA | 126 | 2 | 1 |
| Sparse | 3 | RetryRefresh | 81..100 | 154 | 2 | 0 |
| Dense | 3 | Refresh | 61..80 | 504 | 17 | 0 |
| Dense | 3 | Retry | NA | 168 | 17 | 1 |
| Dense | 3 | RetryRefresh | 81..100 | 224 | 17 | 0 |

With two consecutive repair packets lost, Retry and RetryRefresh cut worst-case
repair time from 60 ticks to 14 ticks (independent of stop phase) while using
3.0x (Retry) or 2.25x (RetryRefresh) fewer extra pose bytes than Refresh in the
dense trace. Under the three-drop negative control, Retry alone exhausts its
three attempts and remains stale at tick 599, whereas RetryRefresh still
converges on the 100-tick safety refresh. Because 127 of 128 markers move every
tick in this trace, synchronized refresh does not increase the 17 packets/tick
dense peak here; a mostly stationary population would show stronger burst
crowding.

## Next check

Carry RetryRefresh into a loopback trial with a shared byte budget across
visitors and a mixed stationary/moving population to test whether staggered
safety refreshes prevent shared-link burst crowding. This replay still has
independent links and idealized reliable control. It cannot establish
throughput, transport security or headset comfort.
