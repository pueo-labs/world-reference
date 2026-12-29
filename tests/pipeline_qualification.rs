#![forbid(unsafe_code)]
//! Integration qualification tests for the provider-neutral 3D asset pipeline (#1):
//! content-addressed deduplicating store, quotas, private drafts, copy vs modify,
//! explicit public promotion, rollback, missing-art fallback, clean-host restore,
//! and two interchangeable clients over loopback TCP.

use shoreline::{
    Bounds, Visitor,
    glb::{
        AdmissionLimits,
        swatch::{SwatchVariant, build_signal_swatch_glb},
    },
    pipeline::{
        AssetStore, AssetVisibility, DraftItem, DraftSession, MeshResolution, Placement, Scene,
        SceneAction, SceneEdit, SceneRefusal, StoreError, StoreQuota, Tint,
    },
};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;

fn fresh_temp_dir(tag: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "shoreline-pipeline-{tag}-{}-{n}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn asset_store_deduplicates_enforces_quotas_and_rejects_tampered_restore() {
    let limits = AdmissionLimits::default();
    let glb_a = build_signal_swatch_glb(SwatchVariant::BaseColorOnly);
    let glb_b = build_signal_swatch_glb(SwatchVariant::MetallicRoughness);

    let tight_quota = StoreQuota {
        max_assets: 1,
        max_total_bytes: glb_a.len(),
    };
    let mut store = AssetStore::new(tight_quota);

    let r1 = store.admit_and_store(&glb_a, &limits).expect("admit a");
    assert!(!r1.deduplicated);
    assert_eq!(r1.total_stored_assets, 1);
    assert_eq!(r1.total_stored_bytes, glb_a.len());

    // Re-uploading identical bytes deduplicates without charging quota twice.
    let r2 = store.admit_and_store(&glb_a, &limits).expect("dedup a");
    assert!(r2.deduplicated);
    assert_eq!(r2.total_stored_assets, 1);
    assert_eq!(r2.total_stored_bytes, glb_a.len());

    // Distinct asset exceeds max_assets quota fail-closed without mutating store.
    assert!(matches!(
        store.admit_and_store(&glb_b, &limits),
        Err(StoreError::QuotaAssets { limit: 1 })
    ));
    assert_eq!(store.asset_count(), 1);

    // Byte quota also fails closed.
    let mut byte_store = AssetStore::new(StoreQuota {
        max_assets: 4,
        max_total_bytes: glb_a.len() + 10,
    });
    byte_store.admit_and_store(&glb_a, &limits).expect("first");
    assert!(matches!(
        byte_store.admit_and_store(&glb_b, &limits),
        Err(StoreError::QuotaBytes { .. })
    ));
    assert_eq!(byte_store.asset_count(), 1);

    // Save to disk and restore cleanly on a fresh store.
    let dir = fresh_temp_dir("store");
    store.save_dir(&dir).expect("save store");
    let loaded = AssetStore::load_dir(&dir, &limits, StoreQuota::default()).expect("load store");
    assert_eq!(loaded.asset_count(), 1);
    assert_eq!(loaded.total_bytes(), glb_a.len());
    assert!(loaded.get(&r1.admitted.sha256).is_some());

    // Tamper a single byte in the stored GLB (preserving valid GLB header/content via swapping to glb_b)
    // and verify digest mismatch fails closed on restore.
    let blob_path = dir.join(format!("{}.glb", r1.admitted.sha256));
    fs::write(&blob_path, &glb_b).expect("tamper blob");
    assert!(matches!(
        AssetStore::load_dir(&dir, &limits, StoreQuota::default()),
        Err(StoreError::DigestMismatch { .. })
    ));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn draft_selective_commit_copy_promote_rollback_and_fallback_parity() {
    let limits = AdmissionLimits::default();
    let mut store = AssetStore::default();
    let shelter_v1 = store
        .admit_and_store(
            &build_signal_swatch_glb(SwatchVariant::BaseColorOnly),
            &limits,
        )
        .expect("v1")
        .admitted;
    let shelter_v2 = store
        .admit_and_store(&build_signal_swatch_glb(SwatchVariant::NormalMap), &limits)
        .expect("v2")
        .admitted;

    // Asset starts as PrivateDraft.
    assert_eq!(
        store.get(&shelter_v1.sha256).unwrap().visibility,
        AssetVisibility::PrivateDraft
    );

    // Draft preview with two items, local tint + undo, commit only dock/shelter.
    let mut draft = DraftSession::default();
    draft
        .add_or_update(DraftItem {
            instance_id: "dock/shelter".into(),
            asset_sha256: shelter_v1.sha256.clone(),
            base_bounds_cm: shelter_v1.bounds_cm,
            placement: Placement::default(),
            tint: Tint {
                rgb: [240, 230, 220],
            },
        })
        .unwrap();
    draft
        .add_or_update(DraftItem {
            instance_id: "dock/draft-only".into(),
            asset_sha256: shelter_v1.sha256.clone(),
            base_bounds_cm: shelter_v1.bounds_cm,
            placement: Placement {
                offset_cm: [300, 0, 0],
                yaw_deg_tenths: 0,
            },
            tint: Tint::default(),
        })
        .unwrap();
    draft
        .preview_tint("dock/shelter", Tint { rgb: [1, 2, 3] })
        .unwrap();
    assert_eq!(draft.get("dock/shelter").unwrap().tint.rgb, [1, 2, 3]);
    assert!(draft.undo());
    assert_eq!(draft.get("dock/shelter").unwrap().tint.rgb, [240, 230, 220]);

    let mut scene = Scene::default();
    let receipts = draft
        .commit_selected(
            &mut scene,
            &mut store,
            Visitor::Builder,
            "shoreline/dock",
            &["dock/shelter"],
            1,
        )
        .expect("selective commit");
    assert_eq!(receipts.len(), 1);
    assert_eq!(scene.instance_ids(), vec!["dock/shelter"]);

    // Placing promotes from PrivateDraft to RegionCommitted, NEVER SharedPublic.
    assert_eq!(
        scene.asset_visibility(&shelter_v1.sha256),
        AssetVisibility::RegionCommitted
    );
    assert_eq!(
        store.get(&shelter_v1.sha256).unwrap().visibility,
        AssetVisibility::RegionCommitted
    );

    // Operator copies dock/shelter into dock/shelter-copy without modifying original or duplicating bytes.
    let bytes_before_copy = store.total_bytes();
    let copy_rec = scene
        .commit(
            Visitor::Operator,
            SceneEdit {
                id: 20,
                expected_revision: 1,
                action: SceneAction::Copy {
                    source_instance_id: "dock/shelter".into(),
                    new_instance_id: "dock/shelter-copy".into(),
                    region: "shoreline/cove".into(),
                    placement: Placement {
                        offset_cm: [500, 0, 100],
                        yaw_deg_tenths: 1800,
                    },
                },
            },
            Some(&mut store),
        )
        .expect("copy");
    assert_eq!(copy_rec.revision, 2);
    assert_eq!(store.total_bytes(), bytes_before_copy);

    let orig = scene
        .inspect(Visitor::Builder, "dock/shelter", &store)
        .unwrap();
    let copy = scene
        .inspect(Visitor::Operator, "dock/shelter-copy", &store)
        .unwrap();
    assert_eq!(orig.instance.owner, Visitor::Builder);
    assert_eq!(copy.instance.owner, Visitor::Operator);
    assert_eq!(orig.instance.asset_sha256, copy.instance.asset_sha256);
    assert_eq!(orig.instance.revision, 1);

    // Builder upgrades dock/shelter to v2 asset, then rolls back to revision 1 cleanly.
    let up_rec = scene
        .commit(
            Visitor::Builder,
            SceneEdit {
                id: 2,
                expected_revision: 2,
                action: SceneAction::UpgradeAsset {
                    instance_id: "dock/shelter".into(),
                    asset_sha256: shelter_v2.sha256.clone(),
                    base_bounds_cm: shelter_v2.bounds_cm,
                },
            },
            Some(&mut store),
        )
        .expect("upgrade");
    assert_eq!(up_rec.revision, 3);
    assert_eq!(up_rec.material_version, 2);
    assert_eq!(
        scene
            .inspect(Visitor::Builder, "dock/shelter", &store)
            .unwrap()
            .instance
            .asset_sha256,
        shelter_v2.sha256
    );

    let rb_rec = scene
        .commit(
            Visitor::Operator,
            SceneEdit {
                id: 21,
                expected_revision: 3,
                action: SceneAction::Rollback {
                    instance_id: "dock/shelter".into(),
                    target_revision: 1,
                },
            },
            Some(&mut store),
        )
        .expect("rollback");
    assert_eq!(rb_rec.revision, 4);
    assert_eq!(rb_rec.material_version, 1);
    let after_rb = scene
        .inspect(Visitor::Operator, "dock/shelter", &store)
        .unwrap();
    assert_eq!(after_rb.instance.asset_sha256, shelter_v1.sha256);
    assert_eq!(after_rb.instance.tint.rgb, [240, 230, 220]);

    // Operator and Observer cannot promote an asset to SharedPublic; Builder can explicitly.
    for role in [Visitor::Operator, Visitor::Observer] {
        assert_eq!(
            scene.commit(
                role,
                SceneEdit {
                    id: 50,
                    expected_revision: 4,
                    action: SceneAction::PromoteAsset {
                        asset_sha256: shelter_v1.sha256.clone(),
                    },
                },
                Some(&mut store),
            ),
            Err(SceneRefusal::Forbidden)
        );
    }
    scene
        .commit(
            Visitor::Builder,
            SceneEdit {
                id: 3,
                expected_revision: 4,
                action: SceneAction::PromoteAsset {
                    asset_sha256: shelter_v1.sha256.clone(),
                },
            },
            Some(&mut store),
        )
        .expect("explicit promote");
    assert_eq!(
        scene.asset_visibility(&shelter_v1.sha256),
        AssetVisibility::SharedPublic
    );

    // Missing asset bytes in an empty client store produce primitive fallback with identical collision/actions.
    let empty_store = AssetStore::default();
    let with_art = scene
        .inspect(Visitor::Operator, "dock/shelter", &store)
        .unwrap();
    let without_art = scene
        .inspect(Visitor::Operator, "dock/shelter", &empty_store)
        .unwrap();
    assert!(with_art.mesh_available);
    assert!(!without_art.mesh_available);
    assert_eq!(with_art.collision_cm, without_art.collision_cm);
    assert_eq!(with_art.allowed_actions, without_art.allowed_actions);
    assert_eq!(
        empty_store.resolve_mesh(&shelter_v1.sha256, without_art.collision_cm),
        MeshResolution::PrimitiveFallback {
            missing_sha256: shelter_v1.sha256,
            collision_cm: without_art.collision_cm,
        }
    );
}

#[test]
fn two_clients_over_loopback_tcp_persist_across_server_restart() {
    let limits = AdmissionLimits::default();
    let quota = StoreQuota::default();
    let dir = fresh_temp_dir("loopback");
    let ckpt_1 = dir.join("world-1.ckpt");
    let ckpt_2 = dir.join("world-2.ckpt");
    let blobs = dir.join("blobs");

    // Seed initial shelter object and persist to disk.
    let mut initial_store = AssetStore::new(quota);
    let shelter = initial_store
        .admit_and_store(
            &build_signal_swatch_glb(SwatchVariant::BaseColorOnly),
            &limits,
        )
        .expect("admit")
        .admitted;
    let mut initial_scene = Scene::default();
    initial_scene
        .commit(
            Visitor::Builder,
            SceneEdit {
                id: 1,
                expected_revision: 0,
                action: SceneAction::Place {
                    instance_id: "dock/shelter".into(),
                    region: "shoreline/dock".into(),
                    asset_sha256: shelter.sha256.clone(),
                    base_bounds_cm: shelter.bounds_cm,
                    placement: Placement::default(),
                    tint: Tint::default(),
                },
            },
            Some(&mut initial_store),
        )
        .expect("place");
    initial_scene.save(&ckpt_1).expect("save ckpt 1");
    initial_store.save_dir(&blobs).expect("save blobs");

    // Helper: run a bounded single-process loopback server handling `max_commands` lines, then save.
    let spawn_server =
        |in_ckpt: PathBuf, out_ckpt: Option<PathBuf>, blob_dir: PathBuf, max_cmds: usize| {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
            let addr = listener.local_addr().expect("local addr");
            let handle = thread::spawn(move || {
                let mut scene = Scene::restore(&in_ckpt).expect("restore scene");
                let mut store = AssetStore::load_dir(
                    &blob_dir,
                    &AdmissionLimits::default(),
                    StoreQuota::default(),
                )
                .expect("load store");
                let mut handled = 0;
                while handled < max_cmds {
                    let (stream, _) = listener.accept().expect("accept");
                    let mut reader = BufReader::new(stream.try_clone().expect("clone"));
                    let mut writer = stream;
                    let mut line = String::new();
                    while handled < max_cmds {
                        line.clear();
                        let n = reader.read_line(&mut line).expect("read line");
                        if n == 0 {
                            break;
                        }
                        let resp = scene.handle_command(&mut store, line.trim());
                        writeln!(writer, "{resp}").expect("write resp");
                        writer.flush().expect("flush");
                        handled += 1;
                    }
                }
                if let Some(save_path) = out_ckpt {
                    scene.save(&save_path).expect("save checkpoint");
                }
            });
            (addr, handle)
        };

    let send = |addr, cmd: &str| -> String {
        let mut stream = TcpStream::connect(addr).expect("connect");
        writeln!(stream, "{cmd}").expect("write");
        stream.flush().expect("flush");
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).expect("read");
        line.trim().to_owned()
    };

    // Process 1: Client A (Builder) and Client B (Operator) inspect, move, tint, and retry idempotently.
    let (addr1, srv1) = spawn_server(ckpt_1.clone(), Some(ckpt_2.clone()), blobs.clone(), 5);
    let inspect_a = send(addr1, "inspect builder dock/shelter");
    let inspect_b = send(addr1, "inspect operator dock/shelter");
    assert!(inspect_a.contains(&shelter.sha256));
    assert!(inspect_b.contains(&shelter.sha256));
    assert!(inspect_a.contains(r#""material_version":1"#));
    assert!(inspect_b.contains(r#""material_version":1"#));

    let move_a = send(addr1, "move builder dock/shelter 2 1 30 0 -10 900");
    assert!(move_a.contains(r#""revision":2"#));

    let tint_b = send(addr1, "tint operator dock/shelter 7 2 180 140 90");
    assert!(tint_b.contains(r#""revision":3"#));
    assert!(tint_b.contains(r#""material_version":2"#));

    // Exact idempotent retry returns the original receipt without advancing revision.
    let tint_b_retry = send(addr1, "tint operator dock/shelter 7 2 180 140 90");
    assert_eq!(tint_b, tint_b_retry);
    srv1.join().expect("server 1 join");

    // Process 2 (fresh restart from ckpt_2): verify persisted state, observer refusal, conflict -> retry.
    let (addr2, srv2) = spawn_server(ckpt_2.clone(), None, blobs.clone(), 5);
    let after_restart = send(addr2, "inspect observer dock/shelter");
    assert!(after_restart.contains(r#""revision":3"#));
    assert!(after_restart.contains(r#""placement_cm":[30,0,-10]"#));
    assert!(after_restart.contains(r#""tint_rgb":[180,140,90]"#));
    assert!(after_restart.contains(r#""allowed_actions":[]"#));

    let observer_denied = send(addr2, "move observer dock/shelter 1 3 0 0 0 0");
    assert!(observer_denied.contains("forbidden"));

    let conflict = send(addr2, "move builder dock/shelter 3 2 60 0 0 0");
    assert!(conflict.contains("conflict"));

    let retry = send(addr2, "move builder dock/shelter 4 3 60 0 0 0");
    assert!(retry.contains(r#""revision":4"#));

    let receipt_lookup = send(addr2, "receipt operator 7");
    assert!(receipt_lookup.contains(r#""revision":3"#));
    srv2.join().expect("server 2 join");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn corrupted_or_forged_world_checkpoint_fails_closed() {
    let dir = fresh_temp_dir("corrupt");
    let valid_ckpt = dir.join("valid.ckpt");
    let mut scene = Scene::default();
    let shelter = build_signal_swatch_glb(SwatchVariant::BaseColorOnly);
    let mut store = AssetStore::default();
    let admitted = store
        .admit_and_store(&shelter, &AdmissionLimits::default())
        .unwrap()
        .admitted;
    scene
        .commit(
            Visitor::Builder,
            SceneEdit {
                id: 1,
                expected_revision: 0,
                action: SceneAction::Place {
                    instance_id: "dock/shelter".into(),
                    region: "shoreline/dock".into(),
                    asset_sha256: admitted.sha256,
                    base_bounds_cm: Bounds {
                        min: [80, 0, 270],
                        max: [120, 150, 330],
                    },
                    placement: Placement::default(),
                    tint: Tint::default(),
                },
            },
            Some(&mut store),
        )
        .unwrap();
    scene.save(&valid_ckpt).unwrap();
    let raw = fs::read(&valid_ckpt).unwrap();

    // Bad header magic rejected.
    let mut bad_magic = raw.clone();
    bad_magic[0] = b'X';
    assert!(Scene::restore_from_bytes(&bad_magic).is_err());

    // Trailing garbage rejected.
    let mut trailing = raw.clone();
    trailing.push(0);
    assert!(Scene::restore_from_bytes(&trailing).is_err());

    // Truncated body rejected.
    assert!(Scene::restore_from_bytes(&raw[..raw.len() - 4]).is_err());

    // Forged author byte (Observer = 3 attempting Place) rejected on replay.
    let mut forged = raw;
    forged[16] = 3;
    assert!(Scene::restore_from_bytes(&forged).is_err());

    let _ = fs::remove_dir_all(&dir);
}
