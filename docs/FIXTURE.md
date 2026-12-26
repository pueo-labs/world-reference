## Local signal experiment

The first part of [gate 1](docs/CLIENT_ENGINE_PLAN.md) runs with Rust and no external crates. Use new paths in a private temporary directory outside this checkout.

    cargo run --locked -- place <first-path>
    cargo run --locked -- toggle <first-path> <second-path> 7 1
    cargo run --locked -- inspect <second-path>

Replace the bracketed arguments before running. Each command starts a fresh process. The builder places the single unlit primitive at dock/signal. The operator toggles it with operation ID 7 at expected revision 1. Inspection should show revision 2, lit, with both authors. Repeating the toggle with the second file as input and a third fresh path returns the original receipt. A different ID with stale revision 1 fails without writing a file.

Only synthetic local data belongs here. Roles are test inputs, with no authentication or networking. Use trusted paths and checkpoints. Replay checks the version, exact length, action permissions, order and a 1,024-edit limit. Checkpoints provide neither tamper detection nor concurrent writer coordination. Each output is a new file. Discard a partial output on failure and retry from the previous checkpoint. In-memory commits alone do not persist. A desktop adapter, collision proxy, linked clients and imports remain open.

Run `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, and `cargo test --locked`. Coverage uses `cargo llvm-cov --locked --fail-under-lines 80`.
