# Static GLB admission and material-swatch witness

This document records the offline, zero-dependency Rust admission gate and synthetic material-swatch fixture for [issue #1](https://github.com/pueo-labs/world-reference/issues/1) and Gate 3 of [the client engine plan](CLIENT_ENGINE_PLAN.md).

## Scope and honest limits

- **What this proves:** a pure-Rust (`#![forbid(unsafe_code)]`, zero external crates) static glTF 2.0 GLB admission validator (`shoreline::glb::admit_glb`, CLI `shoreline validate-glb IN`), deterministic SHA-256 content addressing, conservative integer-centimetre geometry bounds matching `SignalView::COLLISION`, normative material-channel transfer/layout verification across six isolated synthetic swatches, and missing-art fallback parity on `Shoreline::signal()`.
- **What remains open:** packaged Unreal Engine 5.9 and Godot 4.8 visual imports, real GPU/VRAM frame-time captures, and optional Khronos `glTF-Validator` cross-checks on native engine builds. No packaged engine qualification is claimed here.

## Admission subset and limits

`AdmissionLimits::default()` enforces a self-contained static glTF 2.0 GLB subset independently of external validators:

- **Container:** GLB v2 header (`glTF`, version `2`), exact 4-byte aligned length, Chunk 0 `JSON` (strict UTF-8, no NUL bytes, duplicate keys, non-finite numbers, or nesting depth > 32), optional Chunk 1 `BIN`, and no trailing bytes or unknown chunks.
- **Self-contained only:** `buffers[*].uri` and `images[*].uri` are rejected (blocking external HTTP/file URLs, path traversal, and data URIs). `extensionsRequired` and `extensionsUsed` are rejected when non-empty.
- **Static-only default:** `animations`, `skins`, `weights`, and morph `targets` are rejected unless `allow_animation` is explicitly enabled.
- **Bounds and geometry:** node hierarchy must be acyclic with finite transforms, unit quaternions, and non-zero scales; `POSITION` vertex floats are scanned directly in BIN for finite values and converted to conservative centimetre `Bounds`; triangle indices are bounds-checked against vertex counts.
- **Images and textures:** PNG (`IHDR` signature + CRC32) and JPEG (`SOF` marker) dimensions are inspected directly from BIN bytes without trusting metadata, enforcing `max_image_dim` (2,048 px) and total decoded RGBA budget (`max_decoded_texture_bytes`, 32 MiB) to reject tiny decompression bombs.
- **Materials:** validates `alphaMode` (`OPAQUE`, `MASK`, `BLEND`), unit-range factors, valid sampler codes, and records each texture slot's normative glTF 2.0 color space and channel contract:
  - `baseColorTexture` and `emissiveTexture`: **sRGB** (alpha linear)
  - `metallicRoughnessTexture`: **linear** (`G` = roughness, `B` = metalness)
  - `normalTexture`: **linear** tangent-space `+Y`
  - `occlusionTexture`: **linear** (`R` = occlusion)

## Synthetic signal swatch witness

`shoreline::glb::swatch::build_signal_swatch_glb` synthesizes six original self-contained GLBs sharing identical box geometry (`[0.80, 0.00, 2.70]` to `[1.20, 1.50, 3.30]` m, matching `SignalView::COLLISION` `[80, 0, 270]..[120, 150, 330]` cm) with embedded 4x4 RGBA PNG textures and deliberately distinct channels so gamma, channel-swap, and normal-Y bugs produce large measurable shifts.

Run locally:

```sh
cargo fmt --check
cargo clippy --all-targets --frozen -- -D warnings
cargo test --frozen
cargo test --frozen --example presence
cargo test --frozen --example asset_gate
cargo run --release --frozen --example asset_gate
```

### Measured release output (Windows x64, `rustc 1.99.1 (58cf8f9c3 2026-10-13)`, `cargo run --release --frozen --example asset_gate`)

| Variant | GLB bytes | Decoded RGBA bytes | Vertices | Triangles | Alpha | Collision match | SHA-256 prefix |
| --- | ---: | ---: | ---: | ---: | --- | --- | --- |
| `base-color-only` | 2,744 | 64 | 24 | 12 | `OPAQUE` | exact | `117e62f87ce2` |
| `metallic-roughness-gb` | 2,764 | 64 | 24 | 12 | `OPAQUE` | exact | `bdf035c1814e` |
| `normal-tangent-plus-y` | 2,764 | 64 | 24 | 12 | `OPAQUE` | exact | `7988c036b5c1` |
| `occlusion-r` | 2,760 | 64 | 24 | 12 | `OPAQUE` | exact | `22b6909f10ea` |
| `emissive-srgb` | 2,772 | 64 | 24 | 12 | `OPAQUE` | exact | `63961a4d74b4` |
| `alpha-mask` | 2,776 | 64 | 24 | 12 | `MASK` | exact | `d1e7a3aa13bc` |

Channel witness under neutral tilted directional light `(0, 0.5, 0.866)`:
- sRGB base color `188`: normative linear `0.5029` vs erroneous linear-as-is `0.7373` (`+0.2344` distortion).
- Linear metallicRoughness `[250, 204, 51]`: normative `roughness(G) = 0.8000`, `metalness(B) = 0.2000` (ignoring R distractor `250`); erroneous sRGB decode shifts roughness to `0.6038` (`-0.1962` distortion).
- Linear occlusion `[128, 255, 255]`: normative `occlusion(R) = 0.5020` (distinct from G/B distractors `1.0`).
- Tangent-space normal `+Y` `[128, 191, 238]` vs inverted `-Y` `[128, 64, 238]`: `n_dot_l` drops from `1.0000` to `0.5017` (`-0.4983` shift).
- `alpha-mask` (`alphaCutoff = 0.5`): `0.50` pass fraction.

## Negative controls and fallback parity

`tests/glb_admission.rs` verifies:
- NIST FIPS 180-4 SHA-256 test vectors.
- Rejection of truncated files, bad magic/version, trailing bytes, external/data/traversal URIs, unsupported extensions (`KHR_draco_mesh_compression`), animations/skins, cyclic node hierarchies, non-finite vertex coordinates (`NaN`), zero-scale transforms, invalid sampler codes, and 8192x8192 PNG decompression-bomb headers.
- CLI `shoreline validate-glb` acceptance/rejection and missing-art fallback: deleting or rejecting GLB bytes leaves persisted `Shoreline` checkpoints, `SignalView::COLLISION`, permitted actions, and receipts unchanged.

## Content-addressed store, draft/commit lifecycle, and two-client pipeline

`shoreline::pipeline` (`src/pipeline.rs`, zero external crates, `#![forbid(unsafe_code)]`) layers a provider-neutral asset store and persistent scene reducer beside `Shoreline` without changing `shore-v1` checkpoints or requiring imports for the base two-visitor fixture:

- **Deduplicating content-addressed store (`AssetStore`):** accepts only `admit_glb`-verified bytes keyed by 64-hex SHA-256, deduplicates identical uploads without double-charging `StoreQuota`, persists `<sha256>.glb` blobs to disk, re-verifies hashes fail-closed on clean-host `load_dir` restore, and resolves withheld/missing blobs to `MeshResolution::PrimitiveFallback` rather than silently hiding objects.
- **Private draft and explicit promotion (`DraftSession`, `AssetVisibility`):** previews candidate placement/tint edits with local `undo` before selectively committing chosen IDs into a target region (`commit_selected`). Assets begin as `private_draft`, move to `region_committed` on placement, and require an explicit authorized `PromoteAsset` command to reach `shared_public`.
- **Instance identity, copy vs modify, rollback, and structured commands (`Scene`):** separates reusable `asset_sha256` and `material_version` from persistent `instance_id`, `region`, `owner`, `placement_cm`, `tint_rgb`, and conservative `collision_cm`. `copy` creates a new instance referencing the same asset hash with zero duplicated store bytes while leaving the original untouched; `rollback` restores an earlier revision while keeping history and asset references intact. `Scene::handle_command` serves renderer-neutral JSON lines (`inspect`, `receipt`, `move`, `tint`, `preview_move`, `preview_tint`, `copy`, `rollback`, `promote`, `store_stats`) with strict `Visitor` permission enforcement and idempotent `(author, op_id)` retry receipts.

Run the two-client qualification example and integration suite locally:

```sh
cargo test --frozen --test pipeline_qualification
cargo test --frozen --example two_client_pipeline
cargo run --release --frozen --example two_client_pipeline
```

Observed release run (Windows x64, `rustc 1.99.1 (58cf8f9c3 2026-10-13)`):
- `two-client pipeline OK: asset=117e62f87ce2 (2744 B, dedup=true, import=162 us), rev=4, material_version=2, cold_fallback=primitive_fallback, total=5244 us`
- `tests/pipeline_qualification.rs` (4/4) verifies quota enforcement, deduplication, tampered-blob restore rejection, private draft undo + selective commit, copy vs modify, explicit `shared_public` promotion, rollback, cold-cache `primitive_fallback`, hostile `world-v1` checkpoint rejection, and two interchangeable clients (desktop adapter + structured CLI) collaborating over loopback TCP (`127.0.0.1:0`) across a server process restart.

## Provider-neutral adapter contract and qualification matrix

`shoreline::providers` (`src/providers.rs`, `src/providers/mesh_builder.rs`, `src/providers/validator.rs`, zero external crates, `#![forbid(unsafe_code)]`) defines a provider-neutral `AssetProvider` trait and an independent round-trip qualification validator (`validate_bundle`, `qualify_provider`) across the three-part synthetic shelter kit (`Shelter`, `Bench`, `SignalLight`, with `SignalLight` matching `SignalView::COLLISION` and `SignalView::unreal_collision()`):

- **Interchangeable offline providers:**
  - `PrimitiveControlProvider` (`primitive-control-v1`): single-box primitive-only control baseline preserving identical collision bounds and interactions.
  - `ParametricKitProvider` (`parametric-kit-v1`): reusable parameter-driven multi-part geometry (posts, roof, slats, emissive signal lens) with two PBR material slots per part and deterministic round-trip edits.
  - `ReconstructedMeshProvider::retopologized()` (`reconstructed-retopo-v1`): independent second local provider with subdivided retopologized topology and a single 32x32 baked PBR atlas, interchangeable with `parametric-kit-v1` via `UpgradeAsset` and `Rollback` without changing collision bounds or permitted actions.
  - `ReconstructedMeshProvider::raw_turntable_countercase()` (`reconstructed-turntable-v1`): dense fused triangle-soup turntable (3,072 triangles and 524,288 decoded RGBA bytes per part, non-editable) that passes raw GLB container syntax checks yet is classified `concept_preview_only` and kept out of the persistent scene.
- **Independent validator (`shoreline::providers::validator` + `shoreline::glb::inspect_geometry_quality`):** enforces GLB admission, non-executable provenance/rights/attribution checks (rejecting URLs, path traversal, `<script>`, wrong coordinate frame, or SHA-256 mismatch), exact world-owned collision parity, BIN-level `[0, 1]` UV and unit-normal/tangent scans, per-part `QualificationBudget` limits, round-trip editability and byte-identical reversibility, deduplicated scene inventory accounting (`unique_assets`, `placed_instances`, `interactive_objects`), and offline CPU pipeline p50/p95/p99 decode+inspect latency.

Run locally:

```sh
cargo test --frozen --test provider_qualification
cargo test --frozen --example provider_qualification
cargo run --release --frozen --example provider_qualification
```

### Measured release output (Linux x64, `rustc 1.100.0 (0ef1bc386 2026-11-09)`, `cargo run --release --frozen --example provider_qualification`)

Note: `p50`/`p95`/`p99` below measure offline CPU Rust GLB decode, attribute validation, and scene inspection only; packaged Unreal Engine 5.9 and Godot 4.8 GPU frame times remain open.

| Provider | Verdict | Unique assets | Placed instances | Interactive objects | Disk bytes | Peak decoded RGBA bytes | Vertices | Triangles | Round-trip editable | Collision parity | Offline CPU p50 / p95 / p99 (us) |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- | --- | --- |
| `primitive-control-v1` | `admitted` | 3 | 4 | 3 | 9,520 | 192 | 72 | 36 | yes | exact | 357 / 497 / 543 |
| `parametric-kit-v1` | `admitted` | 3 | 4 | 3 | 42,420 | 5,120 | 384 | 192 | yes | exact | 839 / 1,351 / 1,815 |
| `reconstructed-retopo-v1` | `admitted` | 3 | 4 | 3 | 60,256 | 12,288 | 486 | 432 | yes | exact | 446 / 519 / 534 |
| `reconstructed-turntable-v1` | `concept_preview_only` | 3 | 0 | 0 | 1,884,792 | 524,288 | 5,202 | 9,216 | no | exact | 6,308 / 9,540 / 9,929 |

Provider swap check: `parametric-kit-v1 (85c8766f78e4)` -> `reconstructed-retopo-v1 (5e07f1304781)` -> `rollback` restored the original hash with identical collision bounds and permitted actions.

