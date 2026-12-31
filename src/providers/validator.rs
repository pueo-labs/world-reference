//! Round-trip editability, geometry, budget, provenance, and inventory qualification validator.

use crate::glb::{AdmissionLimits, AdmittedAsset, ColorSpace, admit_glb, inspect_geometry_quality};
use crate::pipeline::{
    AssetStore, MeshResolution, Placement, Scene, SceneAction, SceneEdit, StoreQuota, Tint,
};
use crate::providers::{AssetProvider, KitPart, PartEdit, ProviderBundle, ProviderKind};
use crate::{Bounds, Visitor};
use std::collections::BTreeSet;
use std::time::Instant;

/// Per-part qualification budgets enforced on top of raw GLB admission limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QualificationBudget {
    pub max_glb_bytes: usize,
    pub max_decoded_texture_bytes: u64,
    pub max_vertices: usize,
    pub max_triangles: usize,
    pub max_materials: usize,
    pub require_unit_uvs: bool,
    pub require_unit_normals: bool,
    pub require_round_trip_edit: bool,
}

impl Default for QualificationBudget {
    fn default() -> Self {
        Self {
            max_glb_bytes: 256 * 1024,
            max_decoded_texture_bytes: 256 * 1024,
            max_vertices: 2_048,
            max_triangles: 2_048,
            max_materials: 4,
            require_unit_uvs: true,
            require_unit_normals: true,
            require_round_trip_edit: true,
        }
    }
}

/// Qualification verdict separating admitted world assets from preview-only or rejected outputs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QualificationVerdict {
    Admitted,
    ConceptPreviewOnly,
    Rejected,
}

impl QualificationVerdict {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Admitted => "admitted",
            Self::ConceptPreviewOnly => "concept_preview_only",
            Self::Rejected => "rejected",
        }
    }
}

/// Specific failure or degradation recorded during bundle or provider qualification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValidationIssue {
    GlbAdmissionFailed(String),
    ProvenanceInvalid(String),
    CollisionParityMismatch {
        expected: Bounds,
        actual: Bounds,
    },
    UvOutOfRange,
    InvalidNormals,
    InvalidTangents,
    InvalidMaterialColorSpace(String),
    BudgetExceeded {
        metric: &'static str,
        actual: u64,
        limit: u64,
    },
    NotRepairable,
    RoundTripEditFailed(String),
    RoundTripNotReversible,
    SceneIntegrationFailed(String),
}

impl ValidationIssue {
    fn is_hard_rejection(&self) -> bool {
        matches!(
            self,
            Self::GlbAdmissionFailed(_)
                | Self::ProvenanceInvalid(_)
                | Self::CollisionParityMismatch { .. }
                | Self::UvOutOfRange
                | Self::InvalidNormals
                | Self::InvalidTangents
                | Self::InvalidMaterialColorSpace(_)
                | Self::SceneIntegrationFailed(_)
        )
    }
}

/// Qualification report for one synthesized kit part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartQualificationReport {
    pub part: KitPart,
    pub verdict: QualificationVerdict,
    pub issues: Vec<ValidationIssue>,
    pub sha256: Option<String>,
    pub edited_sha256: Option<String>,
    pub glb_bytes: usize,
    pub decoded_texture_bytes: u64,
    pub vertex_count: usize,
    pub triangle_count: usize,
    pub material_count: usize,
    pub collision_match: bool,
    pub uvs_valid: bool,
    pub normals_valid: bool,
    pub provenance_valid: bool,
    pub round_trip_editable: bool,
    pub round_trip_reversible: bool,
    pub import_us: u128,
}

/// Explicit inventory, resource, and offline CPU pipeline latency metrics.
/// Note: pipeline latency reflects offline Rust decode/validation/dispatch only,
/// not packaged Unreal Engine or Godot GPU frame times.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SceneInventoryMetrics {
    pub unique_assets: usize,
    pub placed_instances: usize,
    pub interactive_objects: usize,
    pub disk_bytes: usize,
    pub wire_bytes: usize,
    pub peak_decoded_texture_bytes: u64,
    pub fallback_parity_ok: bool,
    pub pipeline_step_p50_us: u128,
    pub pipeline_step_p95_us: u128,
    pub pipeline_step_p99_us: u128,
}

/// Full offline qualification report for one provider across the shelter/bench/light kit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderQualificationReport {
    pub provider_id: String,
    pub provider_version: String,
    pub provider_kind: ProviderKind,
    pub verdict: QualificationVerdict,
    pub parts: Vec<PartQualificationReport>,
    pub inventory: SceneInventoryMetrics,
}

impl ProviderQualificationReport {
    pub fn total_glb_bytes(&self) -> usize {
        self.parts.iter().map(|p| p.glb_bytes).sum()
    }

    pub fn total_decoded_texture_bytes(&self) -> u64 {
        self.parts.iter().map(|p| p.decoded_texture_bytes).sum()
    }

    pub fn total_vertices(&self) -> usize {
        self.parts.iter().map(|p| p.vertex_count).sum()
    }

    pub fn total_triangles(&self) -> usize {
        self.parts.iter().map(|p| p.triangle_count).sum()
    }

    pub fn all_round_trip_editable(&self) -> bool {
        !self.parts.is_empty()
            && self
                .parts
                .iter()
                .all(|p| p.round_trip_editable && p.round_trip_reversible)
    }

    pub fn all_collision_matched(&self) -> bool {
        !self.parts.is_empty() && self.parts.iter().all(|p| p.collision_match)
    }

    /// Plain-ASCII structured JSON summary of this qualification report.
    pub fn json(&self) -> String {
        format!(
            concat!(
                r#"{{"schema":1,"provider_id":"{}","provider_version":"{}","provider_kind":"{}","#,
                r#""verdict":"{}","unique_assets":{},"placed_instances":{},"interactive_objects":{},"#,
                r#""disk_bytes":{},"wire_bytes":{},"peak_decoded_texture_bytes":{},"#,
                r#""total_vertices":{},"total_triangles":{},"collision_parity":{},"#,
                r#""round_trip_editable":{},"fallback_parity":{},"#,
                r#""offline_cpu_p50_us":{},"offline_cpu_p95_us":{},"offline_cpu_p99_us":{}}}"#
            ),
            self.provider_id,
            self.provider_version,
            self.provider_kind.as_str(),
            self.verdict.as_str(),
            self.inventory.unique_assets,
            self.inventory.placed_instances,
            self.inventory.interactive_objects,
            self.inventory.disk_bytes,
            self.inventory.wire_bytes,
            self.inventory.peak_decoded_texture_bytes,
            self.total_vertices(),
            self.total_triangles(),
            self.all_collision_matched(),
            self.all_round_trip_editable(),
            self.inventory.fallback_parity_ok,
            self.inventory.pipeline_step_p50_us,
            self.inventory.pipeline_step_p95_us,
            self.inventory.pipeline_step_p99_us,
        )
    }
}

/// Validate a single synthesized bundle against GLB admission, provenance, geometry, and budgets.
pub fn validate_bundle(
    bundle: &ProviderBundle,
    admission_limits: &AdmissionLimits,
    budget: &QualificationBudget,
) -> PartQualificationReport {
    let t0 = Instant::now();
    let mut issues = Vec::new();

    let admitted = match admit_glb(&bundle.glb_bytes, admission_limits) {
        Ok(asset) => asset,
        Err(err) => {
            issues.push(ValidationIssue::GlbAdmissionFailed(err.to_string()));
            return PartQualificationReport {
                part: bundle.part,
                verdict: QualificationVerdict::Rejected,
                issues,
                sha256: None,
                edited_sha256: None,
                glb_bytes: bundle.glb_bytes.len(),
                decoded_texture_bytes: 0,
                vertex_count: 0,
                triangle_count: 0,
                material_count: 0,
                collision_match: false,
                uvs_valid: false,
                normals_valid: false,
                provenance_valid: false,
                round_trip_editable: false,
                round_trip_reversible: false,
                import_us: t0.elapsed().as_micros(),
            };
        }
    };

    let geom = match inspect_geometry_quality(&bundle.glb_bytes, admission_limits) {
        Ok(q) => q,
        Err(err) => {
            issues.push(ValidationIssue::GlbAdmissionFailed(err.to_string()));
            return PartQualificationReport {
                part: bundle.part,
                verdict: QualificationVerdict::Rejected,
                issues,
                sha256: Some(admitted.sha256),
                edited_sha256: None,
                glb_bytes: admitted.glb_bytes,
                decoded_texture_bytes: admitted.decoded_texture_bytes,
                vertex_count: admitted.vertex_count,
                triangle_count: admitted.triangle_count,
                material_count: admitted.materials.len(),
                collision_match: false,
                uvs_valid: false,
                normals_valid: false,
                provenance_valid: false,
                round_trip_editable: false,
                round_trip_reversible: false,
                import_us: t0.elapsed().as_micros(),
            };
        }
    };

    let prov_issues = validate_provenance(bundle, &admitted.sha256);
    let provenance_valid = prov_issues.is_empty();
    issues.extend(prov_issues);

    let expected_collision = bundle.part.expected_collision_cm();
    let collision_match = admitted.bounds_cm == expected_collision;
    if !collision_match {
        issues.push(ValidationIssue::CollisionParityMismatch {
            expected: expected_collision,
            actual: admitted.bounds_cm,
        });
    }

    let uvs_valid = geom.has_uvs && geom.uvs_in_unit_range;
    if budget.require_unit_uvs && !uvs_valid {
        issues.push(ValidationIssue::UvOutOfRange);
    }

    let normals_valid = geom.has_normals && geom.normals_unit_finite;
    if budget.require_unit_normals && !normals_valid {
        issues.push(ValidationIssue::InvalidNormals);
    }
    if geom.has_tangents && !geom.tangents_valid {
        issues.push(ValidationIssue::InvalidTangents);
    }

    issues.extend(validate_material_contracts(&admitted));

    check_budget(
        &mut issues,
        "glb_bytes",
        admitted.glb_bytes as u64,
        budget.max_glb_bytes as u64,
    );
    check_budget(
        &mut issues,
        "decoded_texture_bytes",
        admitted.decoded_texture_bytes,
        budget.max_decoded_texture_bytes,
    );
    check_budget(
        &mut issues,
        "vertices",
        admitted.vertex_count as u64,
        budget.max_vertices as u64,
    );
    check_budget(
        &mut issues,
        "triangles",
        admitted.triangle_count as u64,
        budget.max_triangles as u64,
    );
    check_budget(
        &mut issues,
        "materials",
        admitted.materials.len() as u64,
        budget.max_materials as u64,
    );

    if budget.require_round_trip_edit && !bundle.provenance.repairability.is_editable() {
        issues.push(ValidationIssue::NotRepairable);
    }

    let verdict = classify_verdict(&issues);
    PartQualificationReport {
        part: bundle.part,
        verdict,
        issues,
        sha256: Some(admitted.sha256),
        edited_sha256: None,
        glb_bytes: admitted.glb_bytes,
        decoded_texture_bytes: admitted.decoded_texture_bytes,
        vertex_count: admitted.vertex_count,
        triangle_count: admitted.triangle_count,
        material_count: admitted.materials.len(),
        collision_match,
        uvs_valid,
        normals_valid,
        provenance_valid,
        round_trip_editable: bundle.provenance.repairability.is_editable(),
        round_trip_reversible: false,
        import_us: t0.elapsed().as_micros(),
    }
}

/// Qualify an asset provider across the full shelter/bench/light kit, round-trip edits,
/// deduplicated scene inventory, rollback, missing-art fallback, and offline CPU latency.
pub fn qualify_provider(
    provider: &dyn AssetProvider,
    admission_limits: &AdmissionLimits,
    budget: &QualificationBudget,
    latency_samples: usize,
) -> ProviderQualificationReport {
    let mut part_reports = Vec::with_capacity(KitPart::ALL.len());
    let mut original_bundles = Vec::with_capacity(KitPart::ALL.len());
    let mut edited_bundles = Vec::with_capacity(KitPart::ALL.len());

    for part in KitPart::ALL {
        let spec = part.default_spec();
        let bundle = match provider.synthesize(&spec) {
            Ok(b) => b,
            Err(err) => {
                part_reports.push(PartQualificationReport {
                    part,
                    verdict: QualificationVerdict::Rejected,
                    issues: vec![ValidationIssue::GlbAdmissionFailed(err.to_string())],
                    sha256: None,
                    edited_sha256: None,
                    glb_bytes: 0,
                    decoded_texture_bytes: 0,
                    vertex_count: 0,
                    triangle_count: 0,
                    material_count: 0,
                    collision_match: false,
                    uvs_valid: false,
                    normals_valid: false,
                    provenance_valid: false,
                    round_trip_editable: false,
                    round_trip_reversible: false,
                    import_us: 0,
                });
                continue;
            }
        };

        let mut report = validate_bundle(&bundle, admission_limits, budget);

        // Exercise round-trip edit and deterministic reversibility.
        let edit = PartEdit::default_qualification_edit(part);
        match provider.edit_round_trip(&spec, &edit) {
            Ok(edited) => {
                let edit_report = validate_bundle(&edited, admission_limits, budget);
                let hash_changed =
                    edit_report.sha256.is_some() && edit_report.sha256 != report.sha256;
                let edit_ok = edit_report.verdict == QualificationVerdict::Admitted && hash_changed;
                report.edited_sha256 = edit_report.sha256.clone();
                report.round_trip_editable = edit_ok;
                if !edit_ok {
                    report
                        .issues
                        .push(ValidationIssue::RoundTripEditFailed(if !hash_changed {
                            "round-trip edit produced identical hash".into()
                        } else {
                            "edited bundle failed qualification".into()
                        }));
                }

                // Verify deterministic reversibility back to original spec.
                let reversible = provider
                    .synthesize(&spec)
                    .is_ok_and(|re_orig| re_orig.glb_bytes == bundle.glb_bytes);
                report.round_trip_reversible = reversible;
                if !reversible {
                    report.issues.push(ValidationIssue::RoundTripNotReversible);
                }

                edited_bundles.push((part, edited));
            }
            Err(err) => {
                report.round_trip_editable = false;
                report.round_trip_reversible = false;
                if budget.require_round_trip_edit {
                    report
                        .issues
                        .push(ValidationIssue::RoundTripEditFailed(err.to_string()));
                }
            }
        }

        report.verdict = classify_verdict(&report.issues);
        part_reports.push(report);
        original_bundles.push((part, bundle));
    }

    let overall_verdict = aggregate_verdict(&part_reports);
    let sample_count = latency_samples.max(1);
    let mut step_samples_us = Vec::with_capacity(sample_count);

    let mut unique_hashes = BTreeSet::new();
    let mut disk_bytes = 0usize;
    let mut peak_decoded_texture_bytes = 0u64;
    for (rep, (_, bundle)) in part_reports.iter().zip(&original_bundles) {
        if let Some(hash) = &rep.sha256
            && unique_hashes.insert(hash.clone())
        {
            disk_bytes += bundle.glb_bytes.len();
        }
        peak_decoded_texture_bytes = peak_decoded_texture_bytes.max(rep.decoded_texture_bytes);
    }

    // Only admitted providers are allowed into the authoritative scene; preview-only or
    // rejected providers never mutate world state.
    let mut placed_instances = 0usize;
    let mut interactive_objects = 0usize;
    let mut wire_bytes = 0usize;
    let mut fallback_parity_ok = false;

    if overall_verdict == QualificationVerdict::Admitted {
        match exercise_scene_integration(
            &original_bundles,
            &edited_bundles,
            admission_limits,
            sample_count,
            &mut step_samples_us,
        ) {
            Ok(outcome) => {
                placed_instances = outcome.placed_instances;
                interactive_objects = outcome.interactive_objects;
                wire_bytes = outcome.wire_bytes;
                fallback_parity_ok = outcome.fallback_parity_ok;
            }
            Err(msg) => {
                if let Some(first) = part_reports.first_mut() {
                    first
                        .issues
                        .push(ValidationIssue::SceneIntegrationFailed(msg));
                    first.verdict = QualificationVerdict::Rejected;
                }
            }
        }
    } else if let Some((_, first_bundle)) = original_bundles.first() {
        for _ in 0..sample_count {
            let t = Instant::now();
            let _ = admit_glb(&first_bundle.glb_bytes, admission_limits);
            step_samples_us.push(t.elapsed().as_micros());
        }
    }

    let (p50, p95, p99) = percentiles(&mut step_samples_us);
    let final_verdict = aggregate_verdict(&part_reports);

    ProviderQualificationReport {
        provider_id: provider.provider_id().to_owned(),
        provider_version: provider.provider_version().to_owned(),
        provider_kind: provider.provider_kind(),
        verdict: final_verdict,
        parts: part_reports,
        inventory: SceneInventoryMetrics {
            unique_assets: unique_hashes.len(),
            placed_instances,
            interactive_objects,
            disk_bytes,
            wire_bytes,
            peak_decoded_texture_bytes,
            fallback_parity_ok,
            pipeline_step_p50_us: p50,
            pipeline_step_p95_us: p95,
            pipeline_step_p99_us: p99,
        },
    }
}

struct SceneIntegrationOutcome {
    placed_instances: usize,
    interactive_objects: usize,
    wire_bytes: usize,
    fallback_parity_ok: bool,
}

fn exercise_scene_integration(
    originals: &[(KitPart, ProviderBundle)],
    edited: &[(KitPart, ProviderBundle)],
    admission_limits: &AdmissionLimits,
    sample_count: usize,
    step_samples_us: &mut Vec<u128>,
) -> Result<SceneIntegrationOutcome, String> {
    let mut store = AssetStore::new(StoreQuota::default());
    let mut scene = Scene::default();
    let mut op_id = 1u64;
    let mut wire_bytes = 0usize;
    let mut interactive_objects = 0usize;

    // Admit and place Shelter, Bench, and SignalLight (3 unique assets -> 3 placed instances).
    for (part, bundle) in originals {
        let receipt = store
            .admit_and_store(&bundle.glb_bytes, admission_limits)
            .map_err(|e| e.to_string())?;
        let placed = scene
            .commit(
                Visitor::Builder,
                SceneEdit {
                    id: op_id,
                    expected_revision: scene.revision(),
                    action: SceneAction::Place {
                        instance_id: part.instance_id().to_owned(),
                        region: "shoreline/dock".into(),
                        asset_sha256: receipt.admitted.sha256,
                        base_bounds_cm: receipt.admitted.bounds_cm,
                        placement: Placement::default(),
                        tint: Tint::default(),
                    },
                },
                Some(&mut store),
            )
            .map_err(|e| e.to_string())?;
        wire_bytes += placed.json().len();
        op_id += 1;
        if part.is_interactive() {
            interactive_objects += 1;
        }
    }

    // Copy dock/bench -> dock/bench-2 with zero duplicated asset bytes:
    // unique_assets stays 3 while placed_instances becomes 4 and interactive_objects becomes 3.
    let copy_cmd = format!(
        "copy operator dock/bench dock/bench-2 shoreline/dock {} {} 220 0 0 0",
        op_id,
        scene.revision()
    );
    let copy_resp = scene.handle_command(&mut store, &copy_cmd);
    if copy_resp.contains(r#""ok":false"#) {
        return Err(format!("bench copy failed: {copy_resp}"));
    }
    wire_bytes += copy_cmd.len() + copy_resp.len();
    op_id += 1;
    interactive_objects += 1;

    // Round-trip UpgradeAsset -> inspect -> Rollback on dock/shelter using the edited GLB.
    if let Some((_, edited_shelter)) = edited.iter().find(|(p, _)| *p == KitPart::Shelter) {
        let up_asset = store
            .admit_and_store(&edited_shelter.glb_bytes, admission_limits)
            .map_err(|e| e.to_string())?;
        let up_rec = scene
            .commit(
                Visitor::Builder,
                SceneEdit {
                    id: op_id,
                    expected_revision: scene.revision(),
                    action: SceneAction::UpgradeAsset {
                        instance_id: "dock/shelter".into(),
                        asset_sha256: up_asset.admitted.sha256,
                        base_bounds_cm: up_asset.admitted.bounds_cm,
                    },
                },
                Some(&mut store),
            )
            .map_err(|e| e.to_string())?;
        wire_bytes += up_rec.json().len();
        op_id += 1;

        let rb_rec = scene
            .commit(
                Visitor::Operator,
                SceneEdit {
                    id: op_id,
                    expected_revision: scene.revision(),
                    action: SceneAction::Rollback {
                        instance_id: "dock/shelter".into(),
                        target_revision: 1,
                    },
                },
                Some(&mut store),
            )
            .map_err(|e| e.to_string())?;
        wire_bytes += rb_rec.json().len();
    }

    // Verify missing-art PrimitiveFallback parity on all placed instances with an empty client store.
    let empty_store = AssetStore::default();
    let mut fallback_parity_ok = true;
    for id in scene.instance_ids() {
        let with_art = scene
            .inspect(Visitor::Operator, id, &store)
            .ok_or_else(|| format!("missing instance {id}"))?;
        let without_art = scene
            .inspect(Visitor::Operator, id, &empty_store)
            .ok_or_else(|| format!("missing fallback instance {id}"))?;
        wire_bytes += with_art.json().len();
        let resolved =
            empty_store.resolve_mesh(&without_art.instance.asset_sha256, without_art.collision_cm);
        if !with_art.mesh_available
            || without_art.mesh_available
            || with_art.collision_cm != without_art.collision_cm
            || with_art.allowed_actions != without_art.allowed_actions
            || !matches!(resolved, MeshResolution::PrimitiveFallback { .. })
        {
            fallback_parity_ok = false;
        }
    }

    // Measure repeated offline CPU decode + validate + inspect latency distribution.
    let sample_bundle = &originals[0].1;
    for _ in 0..sample_count {
        let t = Instant::now();
        let _ = admit_glb(&sample_bundle.glb_bytes, admission_limits).map_err(|e| e.to_string())?;
        let _ = inspect_geometry_quality(&sample_bundle.glb_bytes, admission_limits)
            .map_err(|e| e.to_string())?;
        let _ = scene.inspect(Visitor::Operator, "dock/shelter", &store);
        step_samples_us.push(t.elapsed().as_micros());
    }

    Ok(SceneIntegrationOutcome {
        placed_instances: scene.instance_ids().len(),
        interactive_objects,
        wire_bytes,
        fallback_parity_ok,
    })
}

fn validate_provenance(bundle: &ProviderBundle, actual_sha256: &str) -> Vec<ValidationIssue> {
    let mut out = Vec::new();
    let p = &bundle.provenance;

    for (field, value) in [
        ("provider_id", p.provider_id.as_str()),
        ("provider_version", p.provider_version.as_str()),
        ("recipe_id", p.recipe_id.as_str()),
        ("license", p.license.as_str()),
        ("attribution", p.attribution.as_str()),
        ("coordinate_frame", p.coordinate_frame.as_str()),
    ] {
        if let Some(reason) = check_safe_metadata_text(field, value) {
            out.push(ValidationIssue::ProvenanceInvalid(reason));
        }
    }

    if p.coordinate_frame != "gltf-y-up-metres" {
        out.push(ValidationIssue::ProvenanceInvalid(format!(
            "unsupported coordinate_frame: {}",
            p.coordinate_frame
        )));
    }
    if p.declared_sha256 != actual_sha256 {
        out.push(ValidationIssue::ProvenanceInvalid(
            "declared provenance sha256 does not match GLB bytes".into(),
        ));
    }
    if p.expected_collision_cm != bundle.part.expected_collision_cm() {
        out.push(ValidationIssue::ProvenanceInvalid(
            "provenance expected_collision_cm diverges from world-owned proxy".into(),
        ));
    }
    if p.pivot_cm != bundle.part.default_pivot_cm() {
        out.push(ValidationIssue::ProvenanceInvalid(
            "provenance pivot_cm diverges from kit specification".into(),
        ));
    }
    if p.interactive != bundle.part.is_interactive() {
        out.push(ValidationIssue::ProvenanceInvalid(
            "provenance interactive flag diverges from kit specification".into(),
        ));
    }
    out
}

fn check_safe_metadata_text(field: &str, value: &str) -> Option<String> {
    if value.is_empty() || value.len() > 128 {
        return Some(format!("{field} must be 1..=128 ASCII characters"));
    }
    if !value.bytes().all(|b| (0x20..=0x7E).contains(&b)) {
        return Some(format!("{field} contains non-printable or non-ASCII bytes"));
    }
    let lower = value.to_ascii_lowercase();
    for forbidden in [
        "http://",
        "https://",
        "file://",
        "data:",
        "..",
        "<script",
        "javascript:",
        "eval(",
    ] {
        if lower.contains(forbidden) {
            return Some(format!("{field} contains forbidden token '{forbidden}'"));
        }
    }
    None
}

fn validate_material_contracts(admitted: &AdmittedAsset) -> Vec<ValidationIssue> {
    let mut out = Vec::new();
    if admitted.materials.is_empty() {
        out.push(ValidationIssue::InvalidMaterialColorSpace(
            "asset has zero materials".into(),
        ));
        return out;
    }
    for mat in &admitted.materials {
        if let Some(slot) = mat.base_color_texture
            && slot.color_space != ColorSpace::Srgb
        {
            out.push(ValidationIssue::InvalidMaterialColorSpace(format!(
                "{}: baseColorTexture must be sRGB",
                mat.name
            )));
        }
        if let Some(slot) = mat.emissive_texture
            && slot.color_space != ColorSpace::Srgb
        {
            out.push(ValidationIssue::InvalidMaterialColorSpace(format!(
                "{}: emissiveTexture must be sRGB",
                mat.name
            )));
        }
        if let Some(slot) = mat.metallic_roughness_texture
            && slot.color_space != ColorSpace::Linear
        {
            out.push(ValidationIssue::InvalidMaterialColorSpace(format!(
                "{}: metallicRoughnessTexture must be linear",
                mat.name
            )));
        }
        if let Some(slot) = mat.normal_texture
            && slot.color_space != ColorSpace::Linear
        {
            out.push(ValidationIssue::InvalidMaterialColorSpace(format!(
                "{}: normalTexture must be linear",
                mat.name
            )));
        }
        if let Some(slot) = mat.occlusion_texture
            && slot.color_space != ColorSpace::Linear
        {
            out.push(ValidationIssue::InvalidMaterialColorSpace(format!(
                "{}: occlusionTexture must be linear",
                mat.name
            )));
        }
    }
    out
}

fn check_budget(issues: &mut Vec<ValidationIssue>, metric: &'static str, actual: u64, limit: u64) {
    if actual > limit {
        issues.push(ValidationIssue::BudgetExceeded {
            metric,
            actual,
            limit,
        });
    }
}

fn classify_verdict(issues: &[ValidationIssue]) -> QualificationVerdict {
    if issues.is_empty() {
        QualificationVerdict::Admitted
    } else if issues.iter().any(ValidationIssue::is_hard_rejection) {
        QualificationVerdict::Rejected
    } else {
        QualificationVerdict::ConceptPreviewOnly
    }
}

fn aggregate_verdict(parts: &[PartQualificationReport]) -> QualificationVerdict {
    if parts.is_empty()
        || parts
            .iter()
            .any(|p| p.verdict == QualificationVerdict::Rejected)
    {
        QualificationVerdict::Rejected
    } else if parts
        .iter()
        .any(|p| p.verdict == QualificationVerdict::ConceptPreviewOnly)
    {
        QualificationVerdict::ConceptPreviewOnly
    } else {
        QualificationVerdict::Admitted
    }
}

fn percentiles(samples: &mut [u128]) -> (u128, u128, u128) {
    if samples.is_empty() {
        return (0, 0, 0);
    }
    samples.sort_unstable();
    let pick = |num: usize, den: usize| -> u128 {
        let idx = ((samples.len() - 1) * num) / den;
        samples[idx]
    };
    (pick(50, 100), pick(95, 100), pick(99, 100))
}
