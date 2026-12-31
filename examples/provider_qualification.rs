#![forbid(unsafe_code)]
//! Offline qualification matrix comparing a primitive-only control, two
//! interchangeable local asset providers (`parametric-kit-v1` and
//! `reconstructed-retopo-v1`), and a raw turntable countercase (#1).
//!
//! Run with:
//!   cargo run --release --frozen --example provider_qualification
//!   cargo test --frozen --example provider_qualification

use shoreline::Visitor;
use shoreline::glb::AdmissionLimits;
use shoreline::pipeline::{AssetStore, Placement, Scene, SceneAction, SceneEdit, StoreQuota, Tint};
use shoreline::providers::validator::{
    ProviderQualificationReport, QualificationBudget, qualify_provider,
};
use shoreline::providers::{
    AssetProvider, KitPart, ParametricKitProvider, PrimitiveControlProvider,
    ReconstructedMeshProvider,
};

fn run_matrix(samples: usize) -> Vec<ProviderQualificationReport> {
    let limits = AdmissionLimits::default();
    let budget = QualificationBudget::default();
    let primitive = PrimitiveControlProvider;
    let parametric = ParametricKitProvider;
    let retopo = ReconstructedMeshProvider::retopologized();
    let turntable = ReconstructedMeshProvider::raw_turntable_countercase();

    let providers: [&dyn AssetProvider; 4] = [&primitive, &parametric, &retopo, &turntable];
    providers
        .into_iter()
        .map(|p| qualify_provider(p, &limits, &budget, samples))
        .collect()
}

fn verify_interchangeable_swap() -> Result<String, String> {
    let limits = AdmissionLimits::default();
    let parametric = ParametricKitProvider;
    let retopo = ReconstructedMeshProvider::retopologized();
    let spec = KitPart::Shelter.default_spec();

    let b1 = parametric.synthesize(&spec).map_err(|e| e.to_string())?;
    let b2 = retopo.synthesize(&spec).map_err(|e| e.to_string())?;
    if b1.provenance.declared_sha256 == b2.provenance.declared_sha256 {
        return Err("interchangeable providers produced identical asset hashes".into());
    }

    let mut store = AssetStore::new(StoreQuota::default());
    let r1 = store
        .admit_and_store(&b1.glb_bytes, &limits)
        .map_err(|e| e.to_string())?;
    let r2 = store
        .admit_and_store(&b2.glb_bytes, &limits)
        .map_err(|e| e.to_string())?;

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
                    asset_sha256: r1.admitted.sha256.clone(),
                    base_bounds_cm: r1.admitted.bounds_cm,
                    placement: Placement::default(),
                    tint: Tint::default(),
                },
            },
            Some(&mut store),
        )
        .map_err(|e| e.to_string())?;

    let before = scene
        .inspect(Visitor::Operator, "dock/shelter", &store)
        .ok_or("missing placed shelter")?;

    scene
        .commit(
            Visitor::Builder,
            SceneEdit {
                id: 2,
                expected_revision: 1,
                action: SceneAction::UpgradeAsset {
                    instance_id: "dock/shelter".into(),
                    asset_sha256: r2.admitted.sha256.clone(),
                    base_bounds_cm: r2.admitted.bounds_cm,
                },
            },
            Some(&mut store),
        )
        .map_err(|e| e.to_string())?;

    let swapped = scene
        .inspect(Visitor::Operator, "dock/shelter", &store)
        .ok_or("missing swapped shelter")?;
    if before.collision_cm != swapped.collision_cm
        || before.allowed_actions != swapped.allowed_actions
    {
        return Err("provider swap altered collision proxy or permitted actions".into());
    }

    scene
        .commit(
            Visitor::Operator,
            SceneEdit {
                id: 10,
                expected_revision: 2,
                action: SceneAction::Rollback {
                    instance_id: "dock/shelter".into(),
                    target_revision: 1,
                },
            },
            Some(&mut store),
        )
        .map_err(|e| e.to_string())?;

    let rolled_back = scene
        .inspect(Visitor::Operator, "dock/shelter", &store)
        .ok_or("missing rolled-back shelter")?;
    if rolled_back.instance.asset_sha256 != r1.admitted.sha256 {
        return Err("rollback did not restore original provider asset hash".into());
    }

    Ok(format!(
        "provider swap OK: {} ({}) -> {} ({}) -> rollback restored original hash with identical collision",
        parametric.provider_id(),
        &r1.admitted.sha256[..12],
        retopo.provider_id(),
        &r2.admitted.sha256[..12],
    ))
}

fn main() {
    let reports = run_matrix(40);
    println!(
        "{:<26} {:<20} {:>4} {:>4} {:>4} {:>8} {:>9} {:>5} {:>5} {:<5} {:<5} {:>6} {:>6} {:>6}",
        "provider",
        "verdict",
        "uniq",
        "inst",
        "int",
        "disk_B",
        "dec_pk_B",
        "verts",
        "tris",
        "edit",
        "coll",
        "p50us",
        "p95us",
        "p99us"
    );
    for r in &reports {
        println!(
            "{:<26} {:<20} {:>4} {:>4} {:>4} {:>8} {:>9} {:>5} {:>5} {:<5} {:<5} {:>6} {:>6} {:>6}",
            r.provider_id,
            r.verdict.as_str(),
            r.inventory.unique_assets,
            r.inventory.placed_instances,
            r.inventory.interactive_objects,
            r.inventory.disk_bytes,
            r.inventory.peak_decoded_texture_bytes,
            r.total_vertices(),
            r.total_triangles(),
            if r.all_round_trip_editable() {
                "yes"
            } else {
                "no"
            },
            if r.all_collision_matched() {
                "exact"
            } else {
                "drift"
            },
            r.inventory.pipeline_step_p50_us,
            r.inventory.pipeline_step_p95_us,
            r.inventory.pipeline_step_p99_us,
        );
    }
    match verify_interchangeable_swap() {
        Ok(line) => println!("\n{line}"),
        Err(err) => {
            eprintln!("swap failed: {err}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shoreline::providers::validator::QualificationVerdict;

    #[test]
    fn provider_qualification_matrix_distinguishes_admitted_providers_from_turntable_countercase() {
        let reports = run_matrix(10);
        assert_eq!(reports.len(), 4);

        // Primitive control, parametric kit, and retopologized provider all qualify cleanly.
        for rep in &reports[..3] {
            assert_eq!(
                rep.verdict,
                QualificationVerdict::Admitted,
                "provider {} should be admitted: {:?}",
                rep.provider_id,
                rep.parts
            );
            assert_eq!(rep.inventory.unique_assets, 3);
            assert_eq!(rep.inventory.placed_instances, 4);
            assert_eq!(rep.inventory.interactive_objects, 3);
            assert!(rep.all_round_trip_editable());
            assert!(rep.all_collision_matched());
            assert!(rep.inventory.fallback_parity_ok);
            assert!(rep.json().contains(r#""verdict":"admitted""#));
        }

        // Raw turntable countercase is concept preview only and places zero world instances.
        let turntable = &reports[3];
        assert_eq!(turntable.provider_id, "reconstructed-turntable-v1");
        assert_eq!(turntable.verdict, QualificationVerdict::ConceptPreviewOnly);
        assert_eq!(turntable.inventory.placed_instances, 0);
        assert_eq!(turntable.inventory.interactive_objects, 0);
        assert!(!turntable.all_round_trip_editable());
    }

    #[test]
    fn interchangeable_providers_swap_and_rollback_cleanly() {
        let msg = verify_interchangeable_swap().expect("swap should succeed");
        assert!(msg.contains("provider swap OK"));
    }
}
