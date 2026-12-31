//! Provider-neutral editable 3D asset adapter contract and deterministic local providers.
//!
//! Keeps `Shoreline` and `Scene` independent of any authoring tool, model, or engine
//! while qualifying interchangeable local asset providers against a shared shelter kit
//! (`Shelter`, `Bench`, `SignalLight`) and a primitive-only control baseline.

mod mesh_builder;
pub mod validator;

use crate::glb::sha256_hex;
use crate::{Bounds, SignalView};
use mesh_builder::{BoxPart, MaterialSpec, build_multi_part_glb};
use std::fmt;

/// Canonical parts of the synthetic shoreline shelter kit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum KitPart {
    Shelter,
    Bench,
    SignalLight,
}

impl KitPart {
    pub const ALL: [Self; 3] = [Self::Shelter, Self::Bench, Self::SignalLight];

    pub const fn part_id(self) -> &'static str {
        match self {
            Self::Shelter => "shelter",
            Self::Bench => "bench",
            Self::SignalLight => "signal-light",
        }
    }

    pub const fn instance_id(self) -> &'static str {
        match self {
            Self::Shelter => "dock/shelter",
            Self::Bench => "dock/bench",
            Self::SignalLight => "dock/signal",
        }
    }

    /// World-owned conservative collision proxy in integer centimetres (glTF Y-up).
    /// `SignalLight` matches `SignalView::COLLISION` exactly.
    pub const fn expected_collision_cm(self) -> Bounds {
        match self {
            Self::Shelter => Bounds {
                min: [0, 0, 0],
                max: [300, 260, 240],
            },
            Self::Bench => Bounds {
                min: [0, 0, 0],
                max: [160, 90, 60],
            },
            Self::SignalLight => SignalView::COLLISION,
        }
    }

    /// Default object pivot in integer centimetres (base-aligned in world space).
    pub const fn default_pivot_cm(self) -> [i32; 3] {
        match self {
            Self::Shelter => [0, 0, 0],
            Self::Bench => [0, 0, 0],
            Self::SignalLight => [100, 0, 300],
        }
    }

    /// Whether residents can directly interact with this part (sit/toggle).
    pub const fn is_interactive(self) -> bool {
        match self {
            Self::Shelter => false,
            Self::Bench | Self::SignalLight => true,
        }
    }

    pub const fn default_spec(self) -> KitPartSpec {
        match self {
            Self::Shelter => KitPartSpec {
                part: self,
                primary_albedo_srgb: [152, 118, 88],
                accent_albedo_srgb: [112, 124, 134],
                roughness_u8: 204,
                metalness_u8: 32,
                geometry_variant: 0,
            },
            Self::Bench => KitPartSpec {
                part: self,
                primary_albedo_srgb: [176, 128, 78],
                accent_albedo_srgb: [64, 68, 74],
                roughness_u8: 192,
                metalness_u8: 48,
                geometry_variant: 0,
            },
            Self::SignalLight => KitPartSpec {
                part: self,
                primary_albedo_srgb: [188, 128, 64],
                accent_albedo_srgb: [230, 148, 44],
                roughness_u8: 168,
                metalness_u8: 64,
                geometry_variant: 0,
            },
        }
    }
}

/// Declarative, non-executable authoring parameters for one shelter kit part.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KitPartSpec {
    pub part: KitPart,
    pub primary_albedo_srgb: [u8; 3],
    pub accent_albedo_srgb: [u8; 3],
    pub roughness_u8: u8,
    pub metalness_u8: u8,
    pub geometry_variant: u8,
}

/// Structured edit request used to qualify round-trip editability across providers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PartEdit {
    pub primary_albedo_srgb: Option<[u8; 3]>,
    pub roughness_u8: Option<u8>,
    pub geometry_variant: Option<u8>,
}

impl PartEdit {
    pub const fn default_qualification_edit(part: KitPart) -> Self {
        match part {
            KitPart::Shelter => Self {
                primary_albedo_srgb: Some([138, 108, 82]),
                roughness_u8: Some(184),
                geometry_variant: Some(1),
            },
            KitPart::Bench => Self {
                primary_albedo_srgb: Some([190, 142, 92]),
                roughness_u8: Some(172),
                geometry_variant: Some(1),
            },
            KitPart::SignalLight => Self {
                primary_albedo_srgb: Some([204, 140, 72]),
                roughness_u8: Some(148),
                geometry_variant: Some(1),
            },
        }
    }

    pub fn apply(self, spec: &KitPartSpec) -> KitPartSpec {
        KitPartSpec {
            part: spec.part,
            primary_albedo_srgb: self.primary_albedo_srgb.unwrap_or(spec.primary_albedo_srgb),
            accent_albedo_srgb: spec.accent_albedo_srgb,
            roughness_u8: self.roughness_u8.unwrap_or(spec.roughness_u8),
            metalness_u8: spec.metalness_u8,
            geometry_variant: self.geometry_variant.unwrap_or(spec.geometry_variant),
        }
    }
}

/// High-level authoring family for comparing control, parametric, and reconstructed paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderKind {
    PrimitiveControl,
    ParametricScripted,
    ReconstructedMesh,
}

impl ProviderKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PrimitiveControl => "primitive_control",
            Self::ParametricScripted => "parametric_scripted",
            Self::ReconstructedMesh => "reconstructed_mesh",
        }
    }
}

/// Declared repairability/editability tier of an authored asset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Repairability {
    ParametricEditable,
    RetopologizedEditable,
    NonEditableSoup,
}

impl Repairability {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ParametricEditable => "parametric_editable",
            Self::RetopologizedEditable => "retopologized_editable",
            Self::NonEditableSoup => "non_editable_soup",
        }
    }

    pub const fn is_editable(self) -> bool {
        matches!(self, Self::ParametricEditable | Self::RetopologizedEditable)
    }
}

/// Portable rights, attribution, coordinate-frame, and recipe provenance for one asset.
/// Metadata is treated strictly as untrusted content, never as executable authority.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetProvenance {
    pub provider_id: String,
    pub provider_version: String,
    pub provider_kind: ProviderKind,
    pub recipe_id: String,
    pub license: String,
    pub attribution: String,
    pub coordinate_frame: String,
    pub pivot_cm: [i32; 3],
    pub expected_collision_cm: Bounds,
    pub interactive: bool,
    pub repairability: Repairability,
    pub declared_sha256: String,
}

/// Complete output of one asset provider synthesis or round-trip edit call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderBundle {
    pub part: KitPart,
    pub spec: KitPartSpec,
    pub glb_bytes: Vec<u8>,
    pub provenance: AssetProvenance,
}

/// Errors emitted by an asset provider adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderError {
    UnsupportedEdit(&'static str),
    InvalidSpec(&'static str),
}

impl fmt::Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedEdit(msg) => write!(f, "unsupported provider edit: {msg}"),
            Self::InvalidSpec(msg) => write!(f, "invalid kit part spec: {msg}"),
        }
    }
}

impl std::error::Error for ProviderError {}

/// Provider-neutral contract for interchangeable offline 3D asset providers.
pub trait AssetProvider {
    fn provider_id(&self) -> &'static str;
    fn provider_version(&self) -> &'static str;
    fn provider_kind(&self) -> ProviderKind;
    fn synthesize(&self, spec: &KitPartSpec) -> Result<ProviderBundle, ProviderError>;
    fn edit_round_trip(
        &self,
        spec: &KitPartSpec,
        edit: &PartEdit,
    ) -> Result<ProviderBundle, ProviderError>;
}

/// Primitive-only control baseline: single conservative collision box per kit part.
#[derive(Debug, Clone, Copy, Default)]
pub struct PrimitiveControlProvider;

impl AssetProvider for PrimitiveControlProvider {
    fn provider_id(&self) -> &'static str {
        "primitive-control-v1"
    }

    fn provider_version(&self) -> &'static str {
        "1.0.0"
    }

    fn provider_kind(&self) -> ProviderKind {
        ProviderKind::PrimitiveControl
    }

    fn synthesize(&self, spec: &KitPartSpec) -> Result<ProviderBundle, ProviderError> {
        validate_spec(spec)?;
        let bounds = spec.part.expected_collision_cm();
        let parts = [BoxPart {
            min_cm: bounds.min,
            max_cm: bounds.max,
            material_index: 0,
            subdivisions: 1,
        }];
        let emissive = if spec.part == KitPart::SignalLight {
            Some(spec.accent_albedo_srgb)
        } else {
            None
        };
        let materials = [MaterialSpec {
            name: format!("{}-primitive", spec.part.part_id()),
            base_color_rgb: spec.primary_albedo_srgb,
            accent_rgb: spec.primary_albedo_srgb,
            roughness_u8: spec.roughness_u8,
            metalness_u8: spec.metalness_u8,
            emissive_rgb: emissive,
            texture_size: 4,
        }];
        let glb_bytes = build_multi_part_glb(
            "world-reference-primitive-control-v1",
            spec.part.part_id(),
            &parts,
            &materials,
        );
        Ok(make_bundle(
            self,
            *spec,
            glb_bytes,
            Repairability::ParametricEditable,
        ))
    }

    fn edit_round_trip(
        &self,
        spec: &KitPartSpec,
        edit: &PartEdit,
    ) -> Result<ProviderBundle, ProviderError> {
        let updated = edit.apply(spec);
        self.synthesize(&updated)
    }
}

/// Adapter 1: clean reusable parameter-driven multi-part shelter/bench/light kit.
#[derive(Debug, Clone, Copy, Default)]
pub struct ParametricKitProvider;

impl AssetProvider for ParametricKitProvider {
    fn provider_id(&self) -> &'static str {
        "parametric-kit-v1"
    }

    fn provider_version(&self) -> &'static str {
        "1.0.0"
    }

    fn provider_kind(&self) -> ProviderKind {
        ProviderKind::ParametricScripted
    }

    fn synthesize(&self, spec: &KitPartSpec) -> Result<ProviderBundle, ProviderError> {
        validate_spec(spec)?;
        let (parts, materials) = match spec.part {
            KitPart::Shelter => {
                let mut boxes = vec![
                    // Four corner posts.
                    BoxPart {
                        min_cm: [0, 0, 0],
                        max_cm: [16, 230, 16],
                        material_index: 0,
                        subdivisions: 1,
                    },
                    BoxPart {
                        min_cm: [284, 0, 0],
                        max_cm: [300, 230, 16],
                        material_index: 0,
                        subdivisions: 1,
                    },
                    BoxPart {
                        min_cm: [0, 0, 224],
                        max_cm: [16, 230, 240],
                        material_index: 0,
                        subdivisions: 1,
                    },
                    BoxPart {
                        min_cm: [284, 0, 224],
                        max_cm: [300, 230, 240],
                        material_index: 0,
                        subdivisions: 1,
                    },
                    // Rear deck sill.
                    BoxPart {
                        min_cm: [16, 0, 0],
                        max_cm: [284, 14, 16],
                        material_index: 0,
                        subdivisions: 1,
                    },
                    // Roof canopy.
                    BoxPart {
                        min_cm: [0, if spec.geometry_variant == 0 { 230 } else { 224 }, 0],
                        max_cm: [300, 260, 240],
                        material_index: 1,
                        subdivisions: 1,
                    },
                ];
                if spec.geometry_variant > 0 {
                    // Add rear windbreak rail while staying strictly inside collision bounds.
                    boxes.push(BoxPart {
                        min_cm: [16, 92, 0],
                        max_cm: [284, 110, 12],
                        material_index: 0,
                        subdivisions: 1,
                    });
                }
                let mats = vec![
                    MaterialSpec {
                        name: "shelter-timber".into(),
                        base_color_rgb: spec.primary_albedo_srgb,
                        accent_rgb: darken(spec.primary_albedo_srgb, 18),
                        roughness_u8: spec.roughness_u8,
                        metalness_u8: 8,
                        emissive_rgb: None,
                        texture_size: 16,
                    },
                    MaterialSpec {
                        name: "shelter-roof-metal".into(),
                        base_color_rgb: spec.accent_albedo_srgb,
                        accent_rgb: darken(spec.accent_albedo_srgb, 14),
                        roughness_u8: spec.roughness_u8.saturating_sub(48),
                        metalness_u8: spec.metalness_u8.saturating_add(110),
                        emissive_rgb: None,
                        texture_size: 16,
                    },
                ];
                (boxes, mats)
            }
            KitPart::Bench => {
                let mut boxes = vec![
                    // Left and right leg frames.
                    BoxPart {
                        min_cm: [0, 0, 0],
                        max_cm: [12, 46, 60],
                        material_index: 1,
                        subdivisions: 1,
                    },
                    BoxPart {
                        min_cm: [148, 0, 0],
                        max_cm: [160, 46, 60],
                        material_index: 1,
                        subdivisions: 1,
                    },
                    // Seat plank.
                    BoxPart {
                        min_cm: [0, 46, 0],
                        max_cm: [160, 54, 56],
                        material_index: 0,
                        subdivisions: 1,
                    },
                    // Backrest uprights.
                    BoxPart {
                        min_cm: [4, 54, 0],
                        max_cm: [12, 90, 8],
                        material_index: 1,
                        subdivisions: 1,
                    },
                    BoxPart {
                        min_cm: [148, 54, 0],
                        max_cm: [156, 90, 8],
                        material_index: 1,
                        subdivisions: 1,
                    },
                    // Upper backrest slat.
                    BoxPart {
                        min_cm: [0, 72, 0],
                        max_cm: [160, 90, 10],
                        material_index: 0,
                        subdivisions: 1,
                    },
                ];
                if spec.geometry_variant > 0 {
                    // Add lower lumbar slat inside the same conservative collision box.
                    boxes.push(BoxPart {
                        min_cm: [0, 58, 0],
                        max_cm: [160, 68, 10],
                        material_index: 0,
                        subdivisions: 1,
                    });
                }
                let mats = vec![
                    MaterialSpec {
                        name: "bench-cedar".into(),
                        base_color_rgb: spec.primary_albedo_srgb,
                        accent_rgb: darken(spec.primary_albedo_srgb, 16),
                        roughness_u8: spec.roughness_u8,
                        metalness_u8: 0,
                        emissive_rgb: None,
                        texture_size: 16,
                    },
                    MaterialSpec {
                        name: "bench-iron".into(),
                        base_color_rgb: spec.accent_albedo_srgb,
                        accent_rgb: darken(spec.accent_albedo_srgb, 12),
                        roughness_u8: spec.roughness_u8.saturating_sub(40),
                        metalness_u8: 196,
                        emissive_rgb: None,
                        texture_size: 16,
                    },
                ];
                (boxes, mats)
            }
            KitPart::SignalLight => {
                let lens_min_y = if spec.geometry_variant == 0 { 112 } else { 104 };
                let boxes = vec![
                    // Base plinth matching SignalView::COLLISION footprint.
                    BoxPart {
                        min_cm: [80, 0, 270],
                        max_cm: [120, 16, 330],
                        material_index: 0,
                        subdivisions: 1,
                    },
                    // Support column.
                    BoxPart {
                        min_cm: [90, 16, 286],
                        max_cm: [110, lens_min_y, 314],
                        material_index: 0,
                        subdivisions: 1,
                    },
                    // Emissive beacon lens.
                    BoxPart {
                        min_cm: [84, lens_min_y, 278],
                        max_cm: [116, 140, 322],
                        material_index: 1,
                        subdivisions: 1,
                    },
                    // Weather hood reaching top of SignalView::COLLISION.
                    BoxPart {
                        min_cm: [80, 140, 270],
                        max_cm: [120, 150, 330],
                        material_index: 0,
                        subdivisions: 1,
                    },
                ];
                let mats = vec![
                    MaterialSpec {
                        name: "signal-housing".into(),
                        base_color_rgb: spec.primary_albedo_srgb,
                        accent_rgb: darken(spec.primary_albedo_srgb, 20),
                        roughness_u8: spec.roughness_u8,
                        metalness_u8: spec.metalness_u8,
                        emissive_rgb: None,
                        texture_size: 16,
                    },
                    MaterialSpec {
                        name: "signal-beacon-emissive".into(),
                        base_color_rgb: spec.accent_albedo_srgb,
                        accent_rgb: spec.accent_albedo_srgb,
                        roughness_u8: 64,
                        metalness_u8: 0,
                        emissive_rgb: Some(spec.accent_albedo_srgb),
                        texture_size: 16,
                    },
                ];
                (boxes, mats)
            }
        };

        let glb_bytes = build_multi_part_glb(
            "world-reference-parametric-kit-v1",
            spec.part.part_id(),
            &parts,
            &materials,
        );
        Ok(make_bundle(
            self,
            *spec,
            glb_bytes,
            Repairability::ParametricEditable,
        ))
    }

    fn edit_round_trip(
        &self,
        spec: &KitPartSpec,
        edit: &PartEdit,
    ) -> Result<ProviderBundle, ProviderError> {
        let updated = edit.apply(spec);
        self.synthesize(&updated)
    }
}

/// Mode for `ReconstructedMeshProvider`: clean retopologized adapter vs raw turntable countercase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReconstructionProfile {
    RetopologizedEditable,
    RawTurntableCountercase,
}

/// Adapter 2: interchangeable deterministic reconstructed-mesh local provider.
///
/// `retopologized()` implements a clean, budget-compliant second provider with
/// distinct topology and single-atlas PBR baking that swaps seamlessly with
/// `ParametricKitProvider`. `raw_turntable_countercase()` models an un-retopologized
/// image-to-mesh output that exceeds runtime budgets and cannot round-trip edit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReconstructedMeshProvider {
    profile: ReconstructionProfile,
}

impl ReconstructedMeshProvider {
    pub const fn retopologized() -> Self {
        Self {
            profile: ReconstructionProfile::RetopologizedEditable,
        }
    }

    pub const fn raw_turntable_countercase() -> Self {
        Self {
            profile: ReconstructionProfile::RawTurntableCountercase,
        }
    }

    pub const fn profile(self) -> ReconstructionProfile {
        self.profile
    }
}

impl AssetProvider for ReconstructedMeshProvider {
    fn provider_id(&self) -> &'static str {
        match self.profile {
            ReconstructionProfile::RetopologizedEditable => "reconstructed-retopo-v1",
            ReconstructionProfile::RawTurntableCountercase => "reconstructed-turntable-v1",
        }
    }

    fn provider_version(&self) -> &'static str {
        "1.0.0"
    }

    fn provider_kind(&self) -> ProviderKind {
        ProviderKind::ReconstructedMesh
    }

    fn synthesize(&self, spec: &KitPartSpec) -> Result<ProviderBundle, ProviderError> {
        validate_spec(spec)?;
        let bounds = spec.part.expected_collision_cm();

        match self.profile {
            ReconstructionProfile::RetopologizedEditable => {
                // Independent retopologized two-tier subdivided geometry baked to a single 32x32 atlas.
                let mid_y = bounds.min[1]
                    + ((bounds.max[1] - bounds.min[1])
                        * if spec.geometry_variant == 0 { 65 } else { 55 })
                        / 100;
                let inset_x = ((bounds.max[0] - bounds.min[0]) / 12).max(2);
                let inset_z = ((bounds.max[2] - bounds.min[2]) / 12).max(2);
                let parts = [
                    // Lower retopologized shell covering base footprint.
                    BoxPart {
                        min_cm: [bounds.min[0], bounds.min[1], bounds.min[2]],
                        max_cm: [bounds.max[0], mid_y, bounds.max[2]],
                        material_index: 0,
                        subdivisions: 2,
                    },
                    // Recessed mid-section collar.
                    BoxPart {
                        min_cm: [bounds.min[0] + inset_x, mid_y, bounds.min[2] + inset_z],
                        max_cm: [
                            bounds.max[0] - inset_x,
                            bounds.max[1] - 8,
                            bounds.max[2] - inset_z,
                        ],
                        material_index: 0,
                        subdivisions: 2,
                    },
                    // Upper cap preserving exact authoritative bounds.
                    BoxPart {
                        min_cm: [bounds.min[0], bounds.max[1] - 8, bounds.min[2]],
                        max_cm: [bounds.max[0], bounds.max[1], bounds.max[2]],
                        material_index: 0,
                        subdivisions: 2,
                    },
                ];
                let emissive = if spec.part == KitPart::SignalLight {
                    Some(spec.accent_albedo_srgb)
                } else {
                    None
                };
                let materials = [MaterialSpec {
                    name: format!("{}-retopo-atlas", spec.part.part_id()),
                    base_color_rgb: spec.primary_albedo_srgb,
                    accent_rgb: spec.accent_albedo_srgb,
                    roughness_u8: spec.roughness_u8,
                    metalness_u8: spec.metalness_u8,
                    emissive_rgb: emissive,
                    texture_size: 32,
                }];
                let glb_bytes = build_multi_part_glb(
                    "world-reference-reconstructed-retopo-v1",
                    spec.part.part_id(),
                    &parts,
                    &materials,
                );
                Ok(make_bundle(
                    self,
                    *spec,
                    glb_bytes,
                    Repairability::RetopologizedEditable,
                ))
            }
            ReconstructionProfile::RawTurntableCountercase => {
                // Dense fused triangle soup (16x16 per face = 3,072 tris) + 256x256 baked atlas.
                let parts = [BoxPart {
                    min_cm: bounds.min,
                    max_cm: bounds.max,
                    material_index: 0,
                    subdivisions: 16,
                }];
                let materials = [MaterialSpec {
                    name: format!("{}-raw-turntable", spec.part.part_id()),
                    base_color_rgb: spec.primary_albedo_srgb,
                    accent_rgb: spec.accent_albedo_srgb,
                    roughness_u8: spec.roughness_u8,
                    metalness_u8: spec.metalness_u8,
                    emissive_rgb: None,
                    texture_size: 256,
                }];
                let glb_bytes = build_multi_part_glb(
                    "world-reference-reconstructed-turntable-v1",
                    spec.part.part_id(),
                    &parts,
                    &materials,
                );
                Ok(make_bundle(
                    self,
                    *spec,
                    glb_bytes,
                    Repairability::NonEditableSoup,
                ))
            }
        }
    }

    fn edit_round_trip(
        &self,
        spec: &KitPartSpec,
        edit: &PartEdit,
    ) -> Result<ProviderBundle, ProviderError> {
        match self.profile {
            ReconstructionProfile::RetopologizedEditable => {
                let updated = edit.apply(spec);
                self.synthesize(&updated)
            }
            ReconstructionProfile::RawTurntableCountercase => Err(ProviderError::UnsupportedEdit(
                "raw turntable reconstruction is non-editable triangle soup",
            )),
        }
    }
}

fn validate_spec(spec: &KitPartSpec) -> Result<(), ProviderError> {
    if spec.geometry_variant > 3 {
        return Err(ProviderError::InvalidSpec(
            "geometry_variant must be in 0..=3",
        ));
    }
    Ok(())
}

fn darken(rgb: [u8; 3], amount: u8) -> [u8; 3] {
    [
        rgb[0].saturating_sub(amount),
        rgb[1].saturating_sub(amount),
        rgb[2].saturating_sub(amount),
    ]
}

fn make_bundle(
    provider: &dyn AssetProvider,
    spec: KitPartSpec,
    glb_bytes: Vec<u8>,
    repairability: Repairability,
) -> ProviderBundle {
    let declared_sha256 = sha256_hex(&glb_bytes);
    ProviderBundle {
        part: spec.part,
        spec,
        glb_bytes,
        provenance: AssetProvenance {
            provider_id: provider.provider_id().to_owned(),
            provider_version: provider.provider_version().to_owned(),
            provider_kind: provider.provider_kind(),
            recipe_id: format!(
                "shelter-kit/{}/{}-v{}",
                provider.provider_id(),
                spec.part.part_id(),
                spec.geometry_variant
            ),
            license: "CC0-1.0".to_owned(),
            attribution: "pueo-labs synthetic shoreline shelter kit".to_owned(),
            coordinate_frame: "gltf-y-up-metres".to_owned(),
            pivot_cm: spec.part.default_pivot_cm(),
            expected_collision_cm: spec.part.expected_collision_cm(),
            interactive: spec.part.is_interactive(),
            repairability,
            declared_sha256,
        },
    }
}
