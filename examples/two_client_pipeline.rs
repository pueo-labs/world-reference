#![forbid(unsafe_code)]
//! Offline two-client qualification for the provider-neutral 3D asset pipeline (#1).
//!
//! Demonstrates two interchangeable local clients over one shared structured
//! command protocol without external crates, cloud accounts, GPUs, or models:
//! - Client A (desktop adapter with local asset cache and primitive fallback)
//! - Client B (non-rendering structured CLI client operating purely on JSON)

use shoreline::{
    Visitor,
    glb::{
        AdmissionLimits,
        swatch::{SwatchVariant, build_signal_swatch_glb},
    },
    pipeline::{AssetStore, DraftItem, DraftSession, Placement, Scene, StoreQuota, Tint},
};
use std::fs;
use std::path::PathBuf;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

struct DesktopClientAdapter {
    role: &'static str,
    local_cache: AssetStore,
}

impl DesktopClientAdapter {
    fn new(role: &'static str, local_cache: AssetStore) -> Self {
        Self { role, local_cache }
    }

    fn inspect(&self, scene: &mut Scene, server_store: &mut AssetStore, id: &str) -> String {
        let server_view =
            scene.handle_command(server_store, &format!("inspect {} {id}", self.role));
        let local_view = scene
            .inspect(
                match self.role {
                    "builder" => Visitor::Builder,
                    "operator" => Visitor::Operator,
                    _ => Visitor::Observer,
                },
                id,
                &self.local_cache,
            )
            .map(|v| v.json())
            .unwrap_or_default();
        if local_view.is_empty() {
            server_view
        } else {
            local_view
        }
    }

    fn move_object(
        &self,
        scene: &mut Scene,
        store: &mut AssetStore,
        id: &str,
        op_id: u64,
        expected: u64,
        placement: Placement,
    ) -> String {
        scene.handle_command(
            store,
            &format!(
                "move {} {id} {op_id} {expected} {} {} {} {}",
                self.role,
                placement.offset_cm[0],
                placement.offset_cm[1],
                placement.offset_cm[2],
                placement.yaw_deg_tenths
            ),
        )
    }
}

struct StructuredCliClient {
    role: &'static str,
}

impl StructuredCliClient {
    fn new(role: &'static str) -> Self {
        Self { role }
    }

    fn inspect(&self, scene: &mut Scene, store: &mut AssetStore, id: &str) -> String {
        scene.handle_command(store, &format!("inspect {} {id}", self.role))
    }

    fn tint_object(
        &self,
        scene: &mut Scene,
        store: &mut AssetStore,
        id: &str,
        op_id: u64,
        expected: u64,
        rgb: [u8; 3],
    ) -> String {
        scene.handle_command(
            store,
            &format!(
                "tint {} {id} {op_id} {expected} {} {} {}",
                self.role, rgb[0], rgb[1], rgb[2]
            ),
        )
    }

    fn receipt(
        &self,
        scene: &mut Scene,
        store: &mut AssetStore,
        author: &str,
        op_id: u64,
    ) -> String {
        scene.handle_command(store, &format!("receipt {author} {op_id}"))
    }
}

fn temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!(
        "shoreline-two-client-{label}-{}-{nanos}",
        std::process::id()
    ))
}

fn run_qualification() -> Result<String, String> {
    let t0 = Instant::now();
    let limits = AdmissionLimits::default();
    let quota = StoreQuota::default();
    let mut store = AssetStore::new(quota);

    let shelter_glb = build_signal_swatch_glb(SwatchVariant::BaseColorOnly);
    let import_start = Instant::now();
    let first = store
        .admit_and_store(&shelter_glb, &limits)
        .map_err(|e| e.to_string())?;
    let import_us = import_start.elapsed().as_micros();
    let dup = store
        .admit_and_store(&shelter_glb, &limits)
        .map_err(|e| e.to_string())?;
    if !dup.deduplicated || dup.total_stored_assets != 1 {
        return Err("deduplication failed".into());
    }

    // Private draft preview with local undo and selective commit.
    let mut draft = DraftSession::default();
    draft
        .add_or_update(DraftItem {
            instance_id: "dock/shelter".into(),
            asset_sha256: first.admitted.sha256.clone(),
            base_bounds_cm: first.admitted.bounds_cm,
            placement: Placement::default(),
            tint: Tint::default(),
        })
        .map_err(|e| e.to_string())?;
    draft
        .add_or_update(DraftItem {
            instance_id: "dock/uncommitted-bench".into(),
            asset_sha256: first.admitted.sha256.clone(),
            base_bounds_cm: first.admitted.bounds_cm,
            placement: Placement {
                offset_cm: [200, 0, 0],
                yaw_deg_tenths: 900,
            },
            tint: Tint::default(),
        })
        .map_err(|e| e.to_string())?;
    draft
        .preview_move(
            "dock/shelter",
            Placement {
                offset_cm: [999, 0, 0],
                yaw_deg_tenths: 0,
            },
        )
        .map_err(|e| e.to_string())?;
    if !draft.undo() {
        return Err("draft undo failed".into());
    }

    let mut scene = Scene::default();
    let committed = draft
        .commit_selected(
            &mut scene,
            &mut store,
            Visitor::Builder,
            "shoreline/dock",
            &["dock/shelter"],
            1,
        )
        .map_err(|e| e.to_string())?;
    if committed.len() != 1 || scene.instance_ids() != vec!["dock/shelter"] {
        return Err("selective draft commit failed".into());
    }

    let client_a = DesktopClientAdapter::new("builder", store.clone());
    let client_b = StructuredCliClient::new("operator");
    let view_a = client_a.inspect(&mut scene, &mut store, "dock/shelter");
    let view_b = client_b.inspect(&mut scene, &mut store, "dock/shelter");
    if !view_a.contains(&first.admitted.sha256) || !view_b.contains(&first.admitted.sha256) {
        return Err("clients did not observe identical asset hash".into());
    }

    // Client A moves placement; Client B changes tint.
    let move_receipt = client_a.move_object(
        &mut scene,
        &mut store,
        "dock/shelter",
        2,
        1,
        Placement {
            offset_cm: [40, 0, -20],
            yaw_deg_tenths: 450,
        },
    );
    if !move_receipt.contains(r#""revision":2"#) {
        return Err(format!("unexpected move receipt: {move_receipt}"));
    }
    let tint_receipt = client_b.tint_object(
        &mut scene,
        &mut store,
        "dock/shelter",
        10,
        2,
        [210, 170, 120],
    );
    if !tint_receipt.contains(r#""revision":3"#)
        || !tint_receipt.contains(r#""material_version":2"#)
    {
        return Err(format!("unexpected tint receipt: {tint_receipt}"));
    }

    // Persist checkpoint + asset store, simulate clean-host process restart.
    let dir = temp_dir("run");
    let ckpt = dir.join("world.ckpt");
    let blobs = dir.join("assets");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    scene.save(&ckpt).map_err(|e| e.to_string())?;
    store.save_dir(&blobs).map_err(|e| e.to_string())?;
    drop(scene);
    drop(store);

    let mut restored_scene = Scene::restore(&ckpt).map_err(|e| e.to_string())?;
    let mut restored_store =
        AssetStore::load_dir(&blobs, &limits, quota).map_err(|e| e.to_string())?;

    // Verify retained edits, receipts, permission refusal, conflict + deliberate retry, and fallback.
    let rec_b = client_b.receipt(&mut restored_scene, &mut restored_store, "operator", 10);
    if !rec_b.contains(r#""revision":3"#) {
        return Err(format!("missing persisted receipt: {rec_b}"));
    }
    let observer_refused = restored_scene.handle_command(
        &mut restored_store,
        "tint observer dock/shelter 99 3 10 20 30",
    );
    if !observer_refused.contains("forbidden") {
        return Err(format!("observer edit was not refused: {observer_refused}"));
    }
    let conflict = client_a.move_object(
        &mut restored_scene,
        &mut restored_store,
        "dock/shelter",
        3,
        2,
        Placement {
            offset_cm: [50, 0, -20],
            yaw_deg_tenths: 450,
        },
    );
    if !conflict.contains("conflict") {
        return Err(format!("stale edit was not rejected: {conflict}"));
    }
    let retry = client_a.move_object(
        &mut restored_scene,
        &mut restored_store,
        "dock/shelter",
        4,
        3,
        Placement {
            offset_cm: [50, 0, -20],
            yaw_deg_tenths: 450,
        },
    );
    if !retry.contains(r#""revision":4"#) {
        return Err(format!("deliberate retry failed: {retry}"));
    }

    // Cold-cache desktop client with empty AssetStore falls back visibly without losing object state.
    let cold_desktop = DesktopClientAdapter::new("observer", AssetStore::default());
    let fallback_view =
        cold_desktop.inspect(&mut restored_scene, &mut restored_store, "dock/shelter");
    if !fallback_view.contains(r#""mesh_state":"primitive_fallback""#)
        || !fallback_view.contains(r#""revision":4"#)
    {
        return Err(format!("missing-art fallback broken: {fallback_view}"));
    }

    let _ = fs::remove_dir_all(&dir);
    let total_us = t0.elapsed().as_micros();
    Ok(format!(
        "two-client pipeline OK: asset={} ({} B, dedup=true, import={} us), rev=4, material_version=2, cold_fallback=primitive_fallback, total={} us",
        &first.admitted.sha256[..12],
        first.admitted.glb_bytes,
        import_us,
        total_us
    ))
}

fn main() {
    match run_qualification() {
        Ok(summary) => println!("{summary}"),
        Err(err) => {
            eprintln!("error: {err}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_client_shelter_qualification_passes_end_to_end() {
        let summary = run_qualification().expect("qualification should pass");
        assert!(summary.contains("two-client pipeline OK"));
        assert!(summary.contains("rev=4"));
        assert!(summary.contains("cold_fallback=primitive_fallback"));
    }
}
