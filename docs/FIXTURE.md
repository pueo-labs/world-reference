## Local signal experiment

The first part of [gate 1](CLIENT_ENGINE_PLAN.md) runs with Rust and no external crates. Use new paths in a private temporary directory outside this checkout.

    cargo run --locked -- place <first-path>
    cargo run --locked -- describe <first-path> operator
    cargo run --locked -- toggle <first-path> <second-path> 7 1
    cargo run --locked -- inspect <second-path>

Replace the bracketed arguments before running. Each command starts a fresh process. The builder places the single unlit primitive at dock/signal. The operator toggles it with operation ID 7 at expected revision 1. Inspection should show revision 2, lit, with both authors. Repeating the toggle with the second file as input and a third fresh path returns the original receipt. A different ID with stale revision 1 fails without writing a file.

Only synthetic local data belongs here. Roles are test inputs, with no authentication or networking. Use trusted paths and checkpoints. Replay checks the version, exact length, action permissions, order and a 1,024-edit limit. Checkpoints provide neither tamper detection nor concurrent writer coordination. Each output is a new file. Discard a partial output on failure and retry from the previous checkpoint. In-memory commits alone do not persist. A packaged desktop client, linked clients and imports remain open.

Run `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, and `cargo test --locked`. Coverage uses `cargo llvm-cov --locked --fail-under-lines 80`.

### Shared collision and operations

Use `describe IN ROLE` for a single JSON record. Choose builder, operator or observer. These roles simulate local views only. The CLI still acts as the builder for placement and the operator for toggles. Rust consumers can call `Shoreline::signal(visitor)` to get the same state without a renderer. Before placement there is no signal.

On a fresh placement the operator sees

```json
{"schema":1,"id":"dock/signal","revision":1,"lit":false,"placed_by":"builder","last_author":"builder","last_operation":"1","actions":["toggle"],"bounds_cm":{"min":[80,0,270],"max":[120,150,330]}}
```

The pair of last author and operation ID identifies the current receipt. The ID is a decimal string to preserve all 64 bits. Actions list fresh edits at the reported revision. Observers and visitors at the history limit see an empty list. Existing exact retries still return the original receipt. The reducer checks every commit, including stale edits.

Use the same closed box for the signal at every detail level, even with no mesh. The synthetic dock origin is on the deck. The fixture follows [glTF axes](https://registry.khronos.org/glTF/specs/2.0/glTF-2.0.html#coordinate-system-and-units) with Y up and Z forward. The box is in integer centimetres. Divide by 100 for glTF metres. The [Unreal frame](https://dev.epicgames.com/documentation/en-us/unreal-engine/coordinate-system-and-spaces-in-unreal-engine) uses X forward, Y right and Z up, with [centimetres by default](https://dev.epicgames.com/documentation/en-us/unreal-engine/units-of-measurement-in-unreal-engine). Map `(x, y, z)` to `(z, -x, y)`. `SignalView::unreal_collision()` also swaps the extrema on the reflected axis. The native Rust test checks 125 points on, inside and just outside both boxes. No engine build or physics integration is claimed.

### Bounded checkpoint reads

The decoder buffers at most 10,256 bytes for reading, the 16-byte header plus 1,024 records of 10 bytes. The declared count cannot increase that buffer. Replay still checks the header, count, tags, permissions, order, duplicate operations and trailing bytes. The history itself uses additional memory.

Run `cargo test --frozen --lib full_replay_batches_reads_and_still_checks_the_end`. With an in-memory source that fills each request, the full valid checkpoint now takes two underlying reads including the final EOF check. The unbuffered reader at `f0811ee` took 2,051. Short reads remain valid and can take more calls.

A local Windows release comparison on Rust 1.99.1 measured the following warm restores in microseconds. These are observations on one machine, with no latency threshold in CI.

| Receipts | Previous median | Buffered median | Previous p95 | Buffered p95 |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 46 | 35 | 63 | 43 |
| 64 | 253 | 38 | 446 | 54 |
| 256 | 794 | 59 | 846 | 68 |
| 1,024 | 3,611 | 302 | 4,801 | 389 |

To repeat, place once as builder and toggle as operator until the given count, using ascending IDs from 1 and the current revision at each step. Save once per size. In a single process, time only `Shoreline::restore` with `Instant` and check the placement and latest receipt after each call. Discard ten warmups and take sorted samples 50 and 95 of the next 100. Repeat on each build with fresh synthetic files.
