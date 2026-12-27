# Four visitors on the shoreline

The [offline replay](../examples/presence.rs) compares ways to select pose updates before the live test in [gate 5](CLIENT_ENGINE_PLAN.md). It takes no input, reads no checkpoint, opens no socket and includes no renderer. It uses the [signal reducer](FIXTURE.md) for edits.

```sh
cargo run --release --frozen --example presence
cargo test --frozen --example presence
cargo llvm-cov --frozen --all-targets --include-examples --fail-under-lines 80
```

Standard output is one CSV row per visitor and policy in each trace. Standard error gives elapsed time per replay, including generation, encoding, decoding and the correctness checks.

## Trace

For 600 ticks at a simulated 10 Hz, four visitors share 128 moving markers. Visitor 0 jitters at the dock. Visitors 1 through 3 travel between the dock, shelter and ridge along a 300 m path at different offsets. Markers move in patches spaced 10 m apart, with one deliberately oscillating at the cutoff. The dense control compresses the horizontal path and marker spacing by 100, putting everyone in range. The traces always run without camera or mesh input.

Each visitor receives other people and permitted markers. Only visitor 0 can see marker 0, and even that permission disappears for ticks 200 through 259. Authorization is checked before applying any distance rule.

- Full sends every permitted pose.
- Radius sends poses within 10 m, including the boundary.
- Watched enters at 10 m and retains an existing subscription through 12 m. Visitor 1 also watches the dock signal independent of distance. The watch adds no edit authority.

The builder places the signal at tick 0. At 299 an observer tries to toggle it. At 300 the distant operator reconnects, forgets the old projection, resubscribes and toggles. At 301 the operator retries. At 302 the builder submits a stale edit. Receipts, refusals and revision notices use a separate reliable transcript in all three cases. A watch miss counts a tick without the current signal inspection record for the operator, even if a receipt or revision notice arrived.

## Example results

Totals for all four visitors from the Windows release build with Rust 1.99.1 on 2026-12-26 follow.

| Trace | Policy | Pose bytes | Total bytes | Enters | Exits | Watch misses |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Sparse | Full | 3,130,202 | 3,132,525 | 652 | 1 | 0 |
| Sparse | Radius | 187,228 | 189,236 | 1,102 | 1,064 | 579 |
| Sparse | Watched | 211,686 | 213,718 | 754 | 713 | 0 |
| Dense | Full | 3,130,202 | 3,132,525 | 652 | 1 | 0 |
| Dense | Radius | 3,130,202 | 3,132,535 | 652 | 1 | 0 |
| Dense | Watched | 3,130,202 | 3,132,576 | 652 | 1 | 0 |

Watched reduced sparse pose traffic by 14.8x relative to Full. Every visitor individually exceeded 10x. Radius sent less data, but lost the distant signal view. The wider exit threshold cut exits at the jittering dock from 346 to 4. Dense poses cost exactly the same in every policy. Watched added 51 control bytes over Full there. Use Full as the dense control in future tests. Test a watch without the wider exit radius before choosing a production policy.

The decoder received every required nearby pose on the same tick, including resubscription. There were no unauthorized or stale poses. A separate full scan checks each decoded frame using the previous receiver state and floating-point distance. Any mismatch stops the replay. Tests compare all edit outcomes, the original retry receipt and the final lit signal at revision 2 across policies.

## Accounting limits

Each pose frame carries a two-byte tick. Entries and updates each carry a tag, one-byte ID and two signed 32-bit centimetre coordinates. An exit costs two bytes. Reconnect discards local state and counts fresh entries. Total bytes include subscription and watch lines, edit attempts and results including retries, revision notices, and signal JSON snapshots and exits. Control records use local Rust debug text for the edit transcript. Its size can vary by build. This is an example payload budget without network framing, compression or transport overhead.

Thirty separate Windows release processes averaged 33.9 ms of CPU time each for all six replays combined, including startup and output. The process timer was coarse (15.625 ms steps). Elapsed timings and CPU measurements are machine dependent. This trace has no packet loss, concurrent users, rendering, wall-clock pacing or network capacity result. A live reconnect test and 16 and 64 visitor measurements remain separate work.

## When delivery falls behind

The [pose queue experiment](POSE_QUEUES.md) reuses the Watched projection and edit transcript, then adds delivery pauses, dropped records, receiver checks and a marker that stops moving. Its per-record generation tags and separate membership lane change the byte accounting.
