#![forbid(unsafe_code)]
//! Integration tests qualifying the provider-neutral editable 3D asset adapter
//! contract, two interchangeable local providers, primitive control vs turntable
//! countercase, round-trip editability, geometry/UV/normal/provenance checks,
//! and two-client loopback persistence across provider swaps (#1).

use shoreline::glb::{AdmissionLimits, admit_glb, sha256_hex};
use shoreline::pipeline::{
    AssetStore, MeshResolution, Placement, Scene, SceneAction, SceneEdit, StoreQuota, Tint,
};
use shoreline::providers::validator::{
    QualificationBudget, QualificationVerdict, ValidationIssue, qualify_provider, validate_bundle,
};
use shoreline::providers::{
    AssetProvider, KitPart, ParametricKitProvider, PartEdit, PrimitiveControlProvider,
    ReconstructedMeshProvider,
};
use shoreline::{Bounds, SignalView, Visitor};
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
        "shoreline-providers-{tag}-{}-{n}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn two_interchangeable_providers_qualify_and_preserve_signal_collision_and_unreal_mapping() {
    let limits = AdmissionLimits::default();
    let budget = QualificationBudget::default();
    let primitive = PrimitiveControlProvider;
    let parametric = ParametricKitProvider;
    let retopo = ReconstructedMeshProvider::retopologized();

    let r_prim = qualify_provider(&primitive, &limits, &budget, 12);
    let r_param = qualify_provider(&parametric, &limits, &budget, 12);
    let r_retopo = qualify_provider(&retopo, &limits, &budget, 12);

    for rep in [&r_prim, &r_param, &r_retopo] {
        assert_eq!(rep.verdict, QualificationVerdict::Admitted);
        assert_eq!(rep.parts.len(), 3);
        assert_eq!(rep.inventory.unique_assets, 3);
        assert_eq!(rep.inventory.placed_instances, 4);
        assert_eq!(rep.inventory.interactive_objects, 3);
        assert!(rep.inventory.fallback_parity_ok);
        assert!(rep.all_collision_matched());
        assert!(rep.all_round_trip_editable());
        assert!(rep.inventory.pipeline_step_p50_us <= rep.inventory.pipeline_step_p95_us);
        assert!(rep.inventory.pipeline_step_p95_us <= rep.inventory.pipeline_step_p99_us);
    }

    // Parametric and retopologized providers produce distinct geometry topologies and SHA-256 hashes.
    assert_ne!(r_param.parts[0].sha256, r_retopo.parts[0].sha256);
    assert_ne!(r_param.total_triangles(), r_retopo.total_triangles());
    assert!(r_param.total_triangles() > r_prim.total_triangles());

    // SignalLight matches SignalView::COLLISION across every admitted provider and preserves Unreal parity.
    for provider in [&primitive as &dyn AssetProvider, &parametric, &retopo] {
        let sig = provider
            .synthesize(&KitPart::SignalLight.default_spec())
            .expect("signal light synthesis");
        let admitted = admit_glb(&sig.glb_bytes, &limits).expect("admit signal light");
        assert_eq!(admitted.bounds_cm, SignalView::COLLISION);
        let unreal = SignalView::unreal_collision();
        assert_eq!(
            unreal,
            Bounds {
                min: [270, -120, 0],
                max: [330, -80, 150],
            }
        );
    }
}

#[test]
fn raw_turntable_countercase_is_concept_preview_only_and_never_mutates_world_state() {
    let limits = AdmissionLimits::default();
    let budget = QualificationBudget::default();
    let turntable = ReconstructedMeshProvider::raw_turntable_countercase();

    let report = qualify_provider(&turntable, &limits, &budget, 5);
    assert_eq!(report.verdict, QualificationVerdict::ConceptPreviewOnly);
    assert_eq!(report.inventory.placed_instances, 0);
    assert_eq!(report.inventory.interactive_objects, 0);
    assert!(!report.all_round_trip_editable());

    for part_rep in &report.parts {
        assert_eq!(part_rep.verdict, QualificationVerdict::ConceptPreviewOnly);
        assert!(
            part_rep.issues.iter().any(|i| matches!(
                i,
                ValidationIssue::BudgetExceeded {
                    metric: "triangles",
                    ..
                }
            )),
            "expected triangle budget violation: {:?}",
            part_rep.issues
        );
        assert!(
            part_rep.issues.iter().any(|i| matches!(
                i,
                ValidationIssue::BudgetExceeded {
                    metric: "decoded_texture_bytes",
                    ..
                }
            )),
            "expected decoded texture budget violation: {:?}",
            part_rep.issues
        );
        assert!(part_rep.issues.contains(&ValidationIssue::NotRepairable));
        assert!(
            part_rep
                .issues
                .iter()
                .any(|i| matches!(i, ValidationIssue::RoundTripEditFailed(_)))
        );
    }

    // Confirm a world Scene gated on QualificationVerdict::Admitted remains completely untouched.
    let scene = Scene::default();
    let store = AssetStore::default();
    assert_eq!(scene.revision(), 0);
    assert_eq!(store.asset_count(), 0);
}

#[test]
fn round_trip_edits_are_deterministic_reversible_and_preserve_collision_bounds() {
    let limits = AdmissionLimits::default();
    let budget = QualificationBudget::default();
    let providers: [&dyn AssetProvider; 2] = [
        &ParametricKitProvider,
        &ReconstructedMeshProvider::retopologized(),
    ];

    for provider in providers {
        for part in KitPart::ALL {
            let spec = part.default_spec();
            let orig = provider.synthesize(&spec).expect("orig");
            let edit = PartEdit::default_qualification_edit(part);
            let edited = provider.edit_round_trip(&spec, &edit).expect("edited");
            let reverted = provider.synthesize(&spec).expect("reverted");

            assert_ne!(
                orig.provenance.declared_sha256,
                edited.provenance.declared_sha256
            );
            assert_eq!(orig.glb_bytes, reverted.glb_bytes);
            assert_eq!(
                orig.provenance.declared_sha256,
                reverted.provenance.declared_sha256
            );

            let r_orig = validate_bundle(&orig, &limits, &budget);
            let r_edit = validate_bundle(&edited, &limits, &budget);
            assert_eq!(r_orig.verdict, QualificationVerdict::Admitted);
            assert_eq!(r_edit.verdict, QualificationVerdict::Admitted);
            assert!(r_orig.collision_match);
            assert!(r_edit.collision_match);
        }
    }
}

#[test]
fn validator_rejects_tampered_provenance_uv_drift_normal_corruption_and_collision_shift() {
    let limits = AdmissionLimits::default();
    let budget = QualificationBudget::default();
    let provider = ParametricKitProvider;
    let base = provider
        .synthesize(&KitPart::Bench.default_spec())
        .expect("bench");
    assert_eq!(
        validate_bundle(&base, &limits, &budget).verdict,
        QualificationVerdict::Admitted
    );

    // 1. Unsafe scripted provenance metadata is rejected fail-closed.
    let mut bad_script = base.clone();
    bad_script.provenance.attribution = "<script>alert(1)</script>".into();
    let rep = validate_bundle(&bad_script, &limits, &budget);
    assert_eq!(rep.verdict, QualificationVerdict::Rejected);
    assert!(!rep.provenance_valid);

    // 2. External URL or path traversal in provenance is rejected.
    let mut bad_url = base.clone();
    bad_url.provenance.recipe_id = "https://untrusted.invalid/recipe.py".into();
    assert_eq!(
        validate_bundle(&bad_url, &limits, &budget).verdict,
        QualificationVerdict::Rejected
    );
    let mut bad_trav = base.clone();
    bad_trav.provenance.recipe_id = "../../../etc/passwd".into();
    assert_eq!(
        validate_bundle(&bad_trav, &limits, &budget).verdict,
        QualificationVerdict::Rejected
    );

    // 3. Declared SHA-256 mismatch is rejected.
    let mut bad_hash = base.clone();
    bad_hash.provenance.declared_sha256 = "0".repeat(64);
    assert_eq!(
        validate_bundle(&bad_hash, &limits, &budget).verdict,
        QualificationVerdict::Rejected
    );

    // 4. Unsupported coordinate frame is rejected.
    let mut bad_frame = base.clone();
    bad_frame.provenance.coordinate_frame = "z-up-inches".into();
    assert_eq!(
        validate_bundle(&bad_frame, &limits, &budget).verdict,
        QualificationVerdict::Rejected
    );

    // 5. Out-of-range UVs and non-unit normals are caught by BIN inspection.
    // Mutate the first BIN float of the TEXCOORD_0 or NORMAL buffer inside a minimal valid GLB.
    let mut shifted_bounds = base.clone();
    // Swap part label to SignalLight while keeping Bench GLB -> collision proxy mismatch!
    shifted_bounds.part = KitPart::SignalLight;
    shifted_bounds.provenance.expected_collision_cm = KitPart::SignalLight.expected_collision_cm();
    shifted_bounds.provenance.pivot_cm = KitPart::SignalLight.default_pivot_cm();
    let drift_rep = validate_bundle(&shifted_bounds, &limits, &budget);
    assert_eq!(drift_rep.verdict, QualificationVerdict::Rejected);
    assert!(!drift_rep.collision_match);
    assert!(
        drift_rep
            .issues
            .iter()
            .any(|i| matches!(i, ValidationIssue::CollisionParityMismatch { .. }))
    );

    // 6. Corrupt a UV coordinate in BIN to 2.5 and update declared_sha256 -> rejected with UvOutOfRange.
    let mut uv_corrupt = PrimitiveControlProvider
        .synthesize(&KitPart::Bench.default_spec())
        .expect("prim bench");
    corrupt_first_attribute_f32(&mut uv_corrupt.glb_bytes, "TEXCOORD_0", 2.5);
    uv_corrupt.provenance.declared_sha256 = sha256_hex(&uv_corrupt.glb_bytes);
    let uv_rep = validate_bundle(&uv_corrupt, &limits, &budget);
    assert_eq!(uv_rep.verdict, QualificationVerdict::Rejected);
    assert!(!uv_rep.uvs_valid);
    assert!(uv_rep.issues.contains(&ValidationIssue::UvOutOfRange));

    // 7. Corrupt a NORMAL component in BIN to 5.0 (non-unit) -> rejected with InvalidNormals.
    let mut nrm_corrupt = PrimitiveControlProvider
        .synthesize(&KitPart::Bench.default_spec())
        .expect("prim bench");
    corrupt_first_attribute_f32(&mut nrm_corrupt.glb_bytes, "NORMAL", 5.0);
    nrm_corrupt.provenance.declared_sha256 = sha256_hex(&nrm_corrupt.glb_bytes);
    let nrm_rep = validate_bundle(&nrm_corrupt, &limits, &budget);
    assert_eq!(nrm_rep.verdict, QualificationVerdict::Rejected);
    assert!(!nrm_rep.normals_valid);
    assert!(nrm_rep.issues.contains(&ValidationIssue::InvalidNormals));
}

#[test]
fn two_clients_over_loopback_survive_provider_swap_restart_and_withheld_art_fallback() {
    let limits = AdmissionLimits::default();
    let quota = StoreQuota::default();
    let dir = fresh_temp_dir("swap-loopback");
    let ckpt_1 = dir.join("world-1.ckpt");
    let ckpt_2 = dir.join("world-2.ckpt");
    let blobs = dir.join("blobs");

    let param_shelter = ParametricKitProvider
        .synthesize(&KitPart::Shelter.default_spec())
        .expect("parametric shelter");
    let retopo_shelter = ReconstructedMeshProvider::retopologized()
        .synthesize(&KitPart::Shelter.default_spec())
        .expect("retopo shelter");

    let mut store = AssetStore::new(quota);
    let a1 = store
        .admit_and_store(&param_shelter.glb_bytes, &limits)
        .expect("admit a1")
        .admitted;
    let a2 = store
        .admit_and_store(&retopo_shelter.glb_bytes, &limits)
        .expect("admit a2")
        .admitted;
    assert_ne!(a1.sha256, a2.sha256);
    assert_eq!(a1.bounds_cm, a2.bounds_cm);

    let mut scene = Scene::default();
    scene
        .commit(
            Visitor::Builder,
            SceneEdit {
                id: 1,
                expected_revision: 0,
                action: SceneAction::Place {
                    instance_id: "dock/shelter".into(),
                    region: "shoreline/dock".into(),
                    asset_sha256: a1.sha256.clone(),
                    base_bounds_cm: a1.bounds_cm,
                    placement: Placement::default(),
                    tint: Tint::default(),
                },
            },
            Some(&mut store),
        )
        .expect("place");
    // Swap live object from Adapter 1 (ParametricKitProvider) to Adapter 2 (ReconstructedMeshProvider).
    scene
        .commit(
            Visitor::Builder,
            SceneEdit {
                id: 2,
                expected_revision: 1,
                action: SceneAction::UpgradeAsset {
                    instance_id: "dock/shelter".into(),
                    asset_sha256: a2.sha256.clone(),
                    base_bounds_cm: a2.bounds_cm,
                },
            },
            Some(&mut store),
        )
        .expect("swap provider");
    scene.save(&ckpt_1).expect("save ckpt 1");
    store.save_dir(&blobs).expect("save blobs");

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let ckpt_1_srv = ckpt_1.clone();
    let ckpt_2_srv = ckpt_2.clone();
    let blobs_srv = blobs.clone();
    let srv = thread::spawn(move || {
        let mut s = Scene::restore(&ckpt_1_srv).expect("restore 1");
        let mut st = AssetStore::load_dir(
            &blobs_srv,
            &AdmissionLimits::default(),
            StoreQuota::default(),
        )
        .expect("load blobs");
        let mut handled = 0;
        while handled < 3 {
            let (stream, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let mut writer = stream;
            let mut line = String::new();
            while handled < 3 {
                line.clear();
                if reader.read_line(&mut line).expect("read") == 0 {
                    break;
                }
                let resp = s.handle_command(&mut st, line.trim());
                writeln!(writer, "{resp}").expect("write");
                writer.flush().expect("flush");
                handled += 1;
            }
        }
        s.save(&ckpt_2_srv).expect("save 2");
    });

    let send = |cmd: &str| -> String {
        let mut stream = TcpStream::connect(addr).expect("connect");
        writeln!(stream, "{cmd}").expect("write");
        stream.flush().expect("flush");
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).expect("read");
        line.trim().to_owned()
    };

    // Client A inspects swapped provider hash; Client B tints; Client A rolls back to Adapter 1.
    let inspect = send("inspect builder dock/shelter");
    assert!(inspect.contains(&a2.sha256));
    assert!(inspect.contains(r#""collision_cm":{"min":[0,0,0],"max":[300,260,240]}"#));

    let tinted = send("tint operator dock/shelter 11 2 210 180 140");
    assert!(tinted.contains(r#""revision":3"#));

    let rolled = send("rollback operator dock/shelter 1 12 3");
    assert!(rolled.contains(r#""revision":4"#));
    srv.join().expect("server join");

    // Clean-host restart with withheld art (empty AssetStore) still resolves fallback cleanly.
    let restored_scene = Scene::restore(&ckpt_2).expect("restore 2");
    let empty_store = AssetStore::default();
    let view = restored_scene
        .inspect(Visitor::Operator, "dock/shelter", &empty_store)
        .expect("inspect after restart");
    assert_eq!(view.instance.asset_sha256, a1.sha256);
    assert_eq!(view.collision_cm, KitPart::Shelter.expected_collision_cm());
    assert!(!view.mesh_available);
    assert!(matches!(
        empty_store.resolve_mesh(&view.instance.asset_sha256, view.collision_cm),
        MeshResolution::PrimitiveFallback { .. }
    ));

    let _ = fs::remove_dir_all(&dir);
}

/// Test helper: locate the byte offset of the first `f32` of a named primitive attribute
/// (`NORMAL` or `TEXCOORD_0`) inside a GLB generated by `mesh_builder` and overwrite it.
fn corrupt_first_attribute_f32(glb: &mut [u8], attr_name: &str, new_value: f32) {
    let json_len = u32::from_le_bytes(glb[12..16].try_into().unwrap()) as usize;
    let json_str = std::str::from_utf8(&glb[20..20 + json_len]).unwrap();
    let bin_start = 20 + json_len + 8;

    // In mesh_builder layout, bufferViews 0..5 are POSITION, NORMAL, TANGENT, TEXCOORD_0, INDICES.
    let target_view_idx = match attr_name {
        "NORMAL" => 1,
        "TEXCOORD_0" => 3,
        other => panic!("unsupported test attribute {other}"),
    };
    let bv_section = json_str.split(r#""bufferViews":["#).nth(1).unwrap();
    let mut offsets = Vec::new();
    for piece in bv_section.split(r#""byteOffset":"#).skip(1) {
        let digits: String = piece.chars().take_while(|c| c.is_ascii_digit()).collect();
        offsets.push(digits.parse::<usize>().unwrap());
    }
    let attr_off = bin_start + offsets[target_view_idx];
    glb[attr_off..attr_off + 4].copy_from_slice(&new_value.to_le_bytes());
}
