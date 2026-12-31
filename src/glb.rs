//! Pure-Rust, zero-dependency glTF 2.0 GLB admission validator and content hash.
//!
//! Enforces a strict self-contained static subset of glTF 2.0:
//! - GLB version 2 header + exact byte length + aligned JSON/BIN chunks only
//! - No external URIs, data URIs, path traversal, or unknown extensions
//! - Optional static-only gate rejecting animations, skins, and morph targets
//! - Bounded counts, finite transforms, acyclic node hierarchy, and real PNG/JPEG dimensions
//! - Normative glTF 2.0 PBR material-slot reporting (sRGB base/emissive vs linear
//!   metallicRoughness G/B, occlusion R, tangent-space +Y normal)

pub mod image;
mod json;
pub mod swatch;

use crate::Bounds;
use image::{inspect_jpeg, inspect_png};
use json::{JsonError, JsonValue, parse_strict};
use std::collections::BTreeMap;

const GLB_MAGIC: u32 = 0x4654_6C67; // "glTF"
const GLB_VERSION: u32 = 2;
const CHUNK_JSON: u32 = 0x4E4F_534A; // "JSON"
const CHUNK_BIN: u32 = 0x004E_4942; // "BIN\0"

/// Admission limits enforced independently of external validators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdmissionLimits {
    pub max_glb_bytes: usize,
    pub max_json_bytes: usize,
    pub max_json_depth: usize,
    pub max_json_nodes: usize,
    pub max_nodes: usize,
    pub max_meshes: usize,
    pub max_primitives: usize,
    pub max_materials: usize,
    pub max_textures: usize,
    pub max_images: usize,
    pub max_vertices: usize,
    pub max_triangles: usize,
    pub max_image_dim: u32,
    pub max_decoded_texture_bytes: u64,
    pub allow_animation: bool,
}

impl Default for AdmissionLimits {
    fn default() -> Self {
        Self {
            max_glb_bytes: 4 * 1024 * 1024,
            max_json_bytes: 256 * 1024,
            max_json_depth: 32,
            max_json_nodes: 16_384,
            max_nodes: 256,
            max_meshes: 64,
            max_primitives: 256,
            max_materials: 32,
            max_textures: 32,
            max_images: 32,
            max_vertices: 65_536,
            max_triangles: 65_536,
            max_image_dim: 2048,
            max_decoded_texture_bytes: 32 * 1024 * 1024,
            allow_animation: false,
        }
    }
}

/// Color transfer space mandated by the glTF 2.0 material specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorSpace {
    Srgb,
    Linear,
}

impl ColorSpace {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Srgb => "srgb",
            Self::Linear => "linear",
        }
    }
}

/// Normative alpha blending mode for a glTF 2.0 material.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlphaMode {
    Opaque,
    Mask,
    Blend,
}

impl AlphaMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Opaque => "OPAQUE",
            Self::Mask => "MASK",
            Self::Blend => "BLEND",
        }
    }
}

/// Verified texture binding with expected color space and semantic channel mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextureSlot {
    pub texture_index: usize,
    pub image_index: usize,
    pub width: u32,
    pub height: u32,
    pub color_space: ColorSpace,
    pub channels: &'static str,
}

/// Verified PBR material summary for one glTF 2.0 material slot.
#[derive(Debug, Clone, PartialEq)]
pub struct MaterialSlot {
    pub name: String,
    pub alpha_mode: AlphaMode,
    pub alpha_cutoff: f32,
    pub double_sided: bool,
    pub base_color_factor: [f32; 4],
    pub metallic_factor: f32,
    pub roughness_factor: f32,
    pub emissive_factor: [f32; 3],
    pub base_color_texture: Option<TextureSlot>,
    pub metallic_roughness_texture: Option<TextureSlot>,
    pub normal_texture: Option<TextureSlot>,
    pub normal_scale: f32,
    pub occlusion_texture: Option<TextureSlot>,
    pub occlusion_strength: f32,
    pub emissive_texture: Option<TextureSlot>,
}

/// Verified receipt returned when a GLB passes all admission gates.
#[derive(Debug, Clone, PartialEq)]
pub struct AdmittedAsset {
    pub sha256: String,
    pub glb_bytes: usize,
    pub json_bytes: usize,
    pub bin_bytes: usize,
    pub decoded_texture_bytes: u64,
    pub node_count: usize,
    pub mesh_count: usize,
    pub primitive_count: usize,
    pub vertex_count: usize,
    pub triangle_count: usize,
    pub image_count: usize,
    pub bounds_m_min: [f32; 3],
    pub bounds_m_max: [f32; 3],
    pub bounds_cm: Bounds,
    pub materials: Vec<MaterialSlot>,
}

impl AdmittedAsset {
    /// Renderer-neutral JSON summary containing only verified measurements and fixed labels.
    pub fn json(&self) -> String {
        let Bounds {
            min: [x0, y0, z0],
            max: [x1, y1, z1],
        } = self.bounds_cm;
        format!(
            concat!(
                r#"{{"schema":1,"sha256":"{}","glb_bytes":{},"json_bytes":{},"bin_bytes":{},"#,
                r#""decoded_texture_bytes":{},"nodes":{},"meshes":{},"primitives":{},"#,
                r#""vertices":{},"triangles":{},"materials":{},"images":{},"#,
                r#""bounds_cm":{{"min":[{},{},{}],"max":[{},{},{}]}}}}"#
            ),
            self.sha256,
            self.glb_bytes,
            self.json_bytes,
            self.bin_bytes,
            self.decoded_texture_bytes,
            self.node_count,
            self.mesh_count,
            self.primitive_count,
            self.vertex_count,
            self.triangle_count,
            self.materials.len(),
            self.image_count,
            x0,
            y0,
            z0,
            x1,
            y1,
            z1
        )
    }
}

/// Explicit admission rejection reason. Existing world state must never change on rejection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdmissionError {
    OversizedGlb { bytes: usize, limit: usize },
    InvalidHeader(&'static str),
    InvalidChunk(&'static str),
    InvalidJson(JsonError),
    UnsupportedVersion(String),
    UnsupportedExtension(String),
    ExternalUriNotAllowed,
    AnimationNotAllowed,
    InvalidSampler,
    InvalidNodeHierarchy(&'static str),
    NonFiniteTransform,
    NonFiniteGeometry,
    InvalidBufferBounds(&'static str),
    InvalidImage(&'static str),
    OversizedTexture { decoded_bytes: u64, limit: u64 },
    InvalidMaterial(&'static str),
    LimitExceeded(&'static str),
}

impl std::fmt::Display for AdmissionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for AdmissionError {}

/// Validate a self-contained static glTF 2.0 GLB buffer under explicit limits.
pub fn admit_glb(bytes: &[u8], limits: &AdmissionLimits) -> Result<AdmittedAsset, AdmissionError> {
    if bytes.len() > limits.max_glb_bytes {
        return Err(AdmissionError::OversizedGlb {
            bytes: bytes.len(),
            limit: limits.max_glb_bytes,
        });
    }
    let (json_chunk, bin_chunk) = split_glb_chunks(bytes, limits)?;
    let json_text = std::str::from_utf8(json_chunk)
        .map_err(|_| AdmissionError::InvalidChunk("JSON chunk is not valid UTF-8"))?;
    let root_val = parse_strict(json_text, limits.max_json_depth, limits.max_json_nodes)
        .map_err(AdmissionError::InvalidJson)?;
    let root = root_val
        .as_object()
        .ok_or(AdmissionError::InvalidChunk("glTF root must be an object"))?;

    check_asset_and_extensions(root, limits)?;
    let views = validate_buffers_and_views(root, bin_chunk)?;
    let accessors = validate_accessors(root, &views)?;
    let images = validate_images(root, &views, bin_chunk, limits)?;
    let samplers = validate_samplers(root)?;
    let textures = validate_textures(root, &images, samplers, limits)?;
    let materials = validate_materials(root, &textures, &images, limits)?;
    let mesh_stats = validate_meshes(root, &accessors, bin_chunk, materials.len(), limits)?;
    let node_count = validate_nodes(root, mesh_stats.mesh_count, limits)?;

    let decoded_texture_bytes = images
        .iter()
        .try_fold(0u64, |acc, img| acc.checked_add(img.decoded_rgba_bytes()?))
        .ok_or(AdmissionError::OversizedTexture {
            decoded_bytes: u64::MAX,
            limit: limits.max_decoded_texture_bytes,
        })?;
    if decoded_texture_bytes > limits.max_decoded_texture_bytes {
        return Err(AdmissionError::OversizedTexture {
            decoded_bytes: decoded_texture_bytes,
            limit: limits.max_decoded_texture_bytes,
        });
    }

    let bounds_cm = metres_to_bounds_cm(mesh_stats.min_m, mesh_stats.max_m)?;
    Ok(AdmittedAsset {
        sha256: sha256_hex(bytes),
        glb_bytes: bytes.len(),
        json_bytes: json_chunk.len(),
        bin_bytes: bin_chunk.len(),
        decoded_texture_bytes,
        node_count,
        mesh_count: mesh_stats.mesh_count,
        primitive_count: mesh_stats.primitive_count,
        vertex_count: mesh_stats.vertex_count,
        triangle_count: mesh_stats.triangle_count,
        image_count: images.len(),
        bounds_m_min: mesh_stats.min_m,
        bounds_m_max: mesh_stats.max_m,
        bounds_cm,
        materials,
    })
}

/// Verified per-vertex attribute quality scanned directly from GLB BIN buffers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GeometryQuality {
    pub primitive_count: usize,
    pub has_normals: bool,
    pub normals_unit_finite: bool,
    pub has_uvs: bool,
    pub uvs_in_unit_range: bool,
    pub has_tangents: bool,
    pub tangents_valid: bool,
}

/// Inspect vertex NORMAL, TEXCOORD_0, and TANGENT buffers directly in BIN for quality gates.
pub fn inspect_geometry_quality(
    bytes: &[u8],
    limits: &AdmissionLimits,
) -> Result<GeometryQuality, AdmissionError> {
    if bytes.len() > limits.max_glb_bytes {
        return Err(AdmissionError::OversizedGlb {
            bytes: bytes.len(),
            limit: limits.max_glb_bytes,
        });
    }
    let (json_chunk, bin_chunk) = split_glb_chunks(bytes, limits)?;
    let json_text = std::str::from_utf8(json_chunk)
        .map_err(|_| AdmissionError::InvalidChunk("JSON chunk is not valid UTF-8"))?;
    let root_val = parse_strict(json_text, limits.max_json_depth, limits.max_json_nodes)
        .map_err(AdmissionError::InvalidJson)?;
    let root = root_val
        .as_object()
        .ok_or(AdmissionError::InvalidChunk("glTF root must be an object"))?;

    check_asset_and_extensions(root, limits)?;
    let views = validate_buffers_and_views(root, bin_chunk)?;
    let accessors = validate_accessors(root, &views)?;
    let raw_meshes = opt_array(root, "meshes")?;
    if raw_meshes.is_empty() {
        return Err(AdmissionError::InvalidBufferBounds(
            "asset must contain at least one mesh",
        ));
    }

    let mut primitive_count = 0usize;
    let mut all_have_normals = true;
    let mut normals_unit_finite = true;
    let mut all_have_uvs = true;
    let mut uvs_in_unit_range = true;
    let mut all_have_tangents = true;
    let mut tangents_valid = true;

    for raw in raw_meshes {
        let obj = raw
            .as_object()
            .ok_or(AdmissionError::InvalidBufferBounds("mesh must be object"))?;
        let prims = obj.get("primitives").and_then(JsonValue::as_array).ok_or(
            AdmissionError::InvalidBufferBounds("mesh missing primitives"),
        )?;
        for prim in prims {
            primitive_count += 1;
            let attrs = prim
                .as_object()
                .and_then(|p| p.get("attributes"))
                .and_then(JsonValue::as_object)
                .ok_or(AdmissionError::InvalidBufferBounds(
                    "primitive missing attributes",
                ))?;

            if let Some(n_idx) = attrs.get("NORMAL").and_then(JsonValue::as_usize) {
                let acc = *accessors
                    .get(n_idx)
                    .ok_or(AdmissionError::InvalidBufferBounds(
                        "NORMAL accessor out of bounds",
                    ))?;
                if acc.kind != AccessorKind::Vec3
                    || acc.component_type != 5126
                    || !check_unit_vec3(acc, bin_chunk)?
                {
                    normals_unit_finite = false;
                }
            } else {
                all_have_normals = false;
                normals_unit_finite = false;
            }

            if let Some(uv_idx) = attrs.get("TEXCOORD_0").and_then(JsonValue::as_usize) {
                let acc = *accessors
                    .get(uv_idx)
                    .ok_or(AdmissionError::InvalidBufferBounds(
                        "TEXCOORD_0 accessor out of bounds",
                    ))?;
                if acc.kind != AccessorKind::Vec2
                    || acc.component_type != 5126
                    || !check_unit_uvs(acc, bin_chunk)?
                {
                    uvs_in_unit_range = false;
                }
            } else {
                all_have_uvs = false;
                uvs_in_unit_range = false;
            }

            if let Some(t_idx) = attrs.get("TANGENT").and_then(JsonValue::as_usize) {
                let acc = *accessors
                    .get(t_idx)
                    .ok_or(AdmissionError::InvalidBufferBounds(
                        "TANGENT accessor out of bounds",
                    ))?;
                if acc.kind != AccessorKind::Vec4
                    || acc.component_type != 5126
                    || !check_valid_tangents(acc, bin_chunk)?
                {
                    tangents_valid = false;
                }
            } else {
                all_have_tangents = false;
                tangents_valid = false;
            }
        }
    }

    Ok(GeometryQuality {
        primitive_count,
        has_normals: primitive_count > 0 && all_have_normals,
        normals_unit_finite: primitive_count > 0 && normals_unit_finite,
        has_uvs: primitive_count > 0 && all_have_uvs,
        uvs_in_unit_range: primitive_count > 0 && uvs_in_unit_range,
        has_tangents: primitive_count > 0 && all_have_tangents,
        tangents_valid: primitive_count > 0 && tangents_valid,
    })
}

fn read_f32_le(bin_chunk: &[u8], off: usize) -> Result<f32, AdmissionError> {
    let raw: [u8; 4] = bin_chunk
        .get(off..off + 4)
        .ok_or(AdmissionError::InvalidBufferBounds(
            "attribute read out of bounds",
        ))?
        .try_into()
        .map_err(|_| AdmissionError::InvalidBufferBounds("f32 slice error"))?;
    Ok(f32::from_le_bytes(raw))
}

fn check_unit_vec3(acc: Accessor, bin_chunk: &[u8]) -> Result<bool, AdmissionError> {
    for i in 0..acc.count {
        let base = acc.byte_offset + i * acc.byte_stride;
        let x = read_f32_le(bin_chunk, base)?;
        let y = read_f32_le(bin_chunk, base + 4)?;
        let z = read_f32_le(bin_chunk, base + 8)?;
        if !x.is_finite() || !y.is_finite() || !z.is_finite() {
            return Ok(false);
        }
        let len_sq = x * x + y * y + z * z;
        if !(0.95..=1.05).contains(&len_sq) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn check_unit_uvs(acc: Accessor, bin_chunk: &[u8]) -> Result<bool, AdmissionError> {
    for i in 0..acc.count {
        let base = acc.byte_offset + i * acc.byte_stride;
        let u = read_f32_le(bin_chunk, base)?;
        let v = read_f32_le(bin_chunk, base + 4)?;
        if !u.is_finite() || !v.is_finite() {
            return Ok(false);
        }
        if !(-0.001..=1.001).contains(&u) || !(-0.001..=1.001).contains(&v) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn check_valid_tangents(acc: Accessor, bin_chunk: &[u8]) -> Result<bool, AdmissionError> {
    for i in 0..acc.count {
        let base = acc.byte_offset + i * acc.byte_stride;
        let x = read_f32_le(bin_chunk, base)?;
        let y = read_f32_le(bin_chunk, base + 4)?;
        let z = read_f32_le(bin_chunk, base + 8)?;
        let w = read_f32_le(bin_chunk, base + 12)?;
        if !x.is_finite() || !y.is_finite() || !z.is_finite() || !w.is_finite() {
            return Ok(false);
        }
        let len_sq = x * x + y * y + z * z;
        if !(0.95..=1.05).contains(&len_sq) || (w.abs() - 1.0).abs() > 0.01 {
            return Ok(false);
        }
    }
    Ok(true)
}

fn split_glb_chunks<'a>(
    bytes: &'a [u8],
    limits: &AdmissionLimits,
) -> Result<(&'a [u8], &'a [u8]), AdmissionError> {
    if bytes.len() < 20 {
        return Err(AdmissionError::InvalidHeader("GLB shorter than header"));
    }
    let magic = read_u32_le(bytes, 0)?;
    let version = read_u32_le(bytes, 4)?;
    let declared_len = read_u32_le(bytes, 8)? as usize;
    if magic != GLB_MAGIC {
        return Err(AdmissionError::InvalidHeader("bad GLB magic"));
    }
    if version != GLB_VERSION {
        return Err(AdmissionError::InvalidHeader("unsupported GLB version"));
    }
    if declared_len != bytes.len() || !declared_len.is_multiple_of(4) {
        return Err(AdmissionError::InvalidHeader("GLB length mismatch"));
    }

    let json_len = read_u32_le(bytes, 12)? as usize;
    let json_type = read_u32_le(bytes, 16)?;
    if json_type != CHUNK_JSON || !json_len.is_multiple_of(4) {
        return Err(AdmissionError::InvalidChunk(
            "first chunk must be aligned JSON",
        ));
    }
    if json_len > limits.max_json_bytes {
        return Err(AdmissionError::LimitExceeded(
            "JSON chunk exceeds byte limit",
        ));
    }
    let json_end = 20usize
        .checked_add(json_len)
        .ok_or(AdmissionError::InvalidChunk("JSON chunk length overflow"))?;
    let json_chunk = bytes
        .get(20..json_end)
        .ok_or(AdmissionError::InvalidChunk("truncated JSON chunk"))?;

    if json_end == bytes.len() {
        return Ok((json_chunk, &[]));
    }
    if json_end + 8 > bytes.len() {
        return Err(AdmissionError::InvalidChunk(
            "truncated second chunk header",
        ));
    }
    let bin_len = read_u32_le(bytes, json_end)? as usize;
    let bin_type = read_u32_le(bytes, json_end + 4)?;
    if bin_type != CHUNK_BIN || !bin_len.is_multiple_of(4) {
        return Err(AdmissionError::InvalidChunk(
            "second chunk must be aligned BIN",
        ));
    }
    let bin_start = json_end + 8;
    let bin_end = bin_start
        .checked_add(bin_len)
        .ok_or(AdmissionError::InvalidChunk("BIN chunk length overflow"))?;
    if bin_end != bytes.len() {
        return Err(AdmissionError::InvalidChunk(
            "trailing bytes or extra chunks",
        ));
    }
    Ok((json_chunk, &bytes[bin_start..bin_end]))
}

fn check_asset_and_extensions(
    root: &BTreeMap<String, JsonValue>,
    limits: &AdmissionLimits,
) -> Result<(), AdmissionError> {
    let asset = root.get("asset").and_then(JsonValue::as_object).ok_or(
        AdmissionError::UnsupportedVersion("missing asset object".into()),
    )?;
    let version = asset.get("version").and_then(JsonValue::as_str).ok_or(
        AdmissionError::UnsupportedVersion("missing asset.version".into()),
    )?;
    if version != "2.0" {
        return Err(AdmissionError::UnsupportedVersion(version.to_owned()));
    }
    if let Some(min_ver) = asset.get("minVersion") {
        let min_str = min_ver.as_str().ok_or(AdmissionError::UnsupportedVersion(
            "non-string minVersion".into(),
        ))?;
        if min_str != "2.0" {
            return Err(AdmissionError::UnsupportedVersion(min_str.to_owned()));
        }
    }
    for key in ["extensionsRequired", "extensionsUsed"] {
        if let Some(exts) = root.get(key) {
            let list = exts
                .as_array()
                .ok_or(AdmissionError::UnsupportedExtension(key.into()))?;
            if let Some(first) = list.first() {
                let name = first.as_str().unwrap_or("<non-string>");
                return Err(AdmissionError::UnsupportedExtension(name.to_owned()));
            }
        }
    }
    if !limits.allow_animation {
        for key in ["animations", "skins"] {
            if let Some(arr) = root.get(key).and_then(JsonValue::as_array)
                && !arr.is_empty()
            {
                return Err(AdmissionError::AnimationNotAllowed);
            }
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct BufferView {
    offset: usize,
    length: usize,
    stride: Option<usize>,
}

fn validate_buffers_and_views(
    root: &BTreeMap<String, JsonValue>,
    bin_chunk: &[u8],
) -> Result<Vec<BufferView>, AdmissionError> {
    let buffers = opt_array(root, "buffers")?;
    if buffers.len() > 1 {
        return Err(AdmissionError::InvalidBufferBounds(
            "at most one BIN buffer allowed",
        ));
    }
    let buffer_len = if let Some(buf) = buffers.first() {
        let obj = buf
            .as_object()
            .ok_or(AdmissionError::InvalidBufferBounds("buffer must be object"))?;
        if obj.contains_key("uri") {
            return Err(AdmissionError::ExternalUriNotAllowed);
        }
        let len = obj.get("byteLength").and_then(JsonValue::as_usize).ok_or(
            AdmissionError::InvalidBufferBounds("missing buffer byteLength"),
        )?;
        if len > bin_chunk.len() {
            return Err(AdmissionError::InvalidBufferBounds(
                "buffer exceeds BIN chunk",
            ));
        }
        len
    } else {
        0
    };

    let mut views = Vec::new();
    for raw in opt_array(root, "bufferViews")? {
        let obj = raw.as_object().ok_or(AdmissionError::InvalidBufferBounds(
            "bufferView must be object",
        ))?;
        let buffer = obj.get("buffer").and_then(JsonValue::as_usize).ok_or(
            AdmissionError::InvalidBufferBounds("missing bufferView.buffer"),
        )?;
        if buffer >= buffers.len() {
            return Err(AdmissionError::InvalidBufferBounds(
                "bufferView.buffer out of bounds",
            ));
        }
        let offset = obj
            .get("byteOffset")
            .and_then(JsonValue::as_usize)
            .unwrap_or(0);
        let length = obj.get("byteLength").and_then(JsonValue::as_usize).ok_or(
            AdmissionError::InvalidBufferBounds("missing bufferView.byteLength"),
        )?;
        let stride = match obj.get("byteStride") {
            Some(v) => {
                let s = v
                    .as_usize()
                    .ok_or(AdmissionError::InvalidBufferBounds("invalid byteStride"))?;
                if !(4..=252).contains(&s) || !s.is_multiple_of(4) {
                    return Err(AdmissionError::InvalidBufferBounds(
                        "byteStride out of spec range",
                    ));
                }
                Some(s)
            }
            None => None,
        };
        let end = offset
            .checked_add(length)
            .ok_or(AdmissionError::InvalidBufferBounds("bufferView overflow"))?;
        if end > buffer_len {
            return Err(AdmissionError::InvalidBufferBounds(
                "bufferView exceeds buffer",
            ));
        }
        views.push(BufferView {
            offset,
            length,
            stride,
        });
    }
    Ok(views)
}

#[derive(Clone, Copy)]
struct Accessor {
    view_index: usize,
    byte_offset: usize,
    component_type: u32,
    count: usize,
    kind: AccessorKind,
    byte_stride: usize,
    elem_size: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AccessorKind {
    Scalar,
    Vec2,
    Vec3,
    Vec4,
    Mat2,
    Mat3,
    Mat4,
}

impl AccessorKind {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "SCALAR" => Some(Self::Scalar),
            "VEC2" => Some(Self::Vec2),
            "VEC3" => Some(Self::Vec3),
            "VEC4" => Some(Self::Vec4),
            "MAT2" => Some(Self::Mat2),
            "MAT3" => Some(Self::Mat3),
            "MAT4" => Some(Self::Mat4),
            _ => None,
        }
    }

    const fn components(self) -> usize {
        match self {
            Self::Scalar => 1,
            Self::Vec2 => 2,
            Self::Vec3 => 3,
            Self::Vec4 | Self::Mat2 => 4,
            Self::Mat3 => 9,
            Self::Mat4 => 16,
        }
    }
}

fn component_size(code: u32) -> Option<usize> {
    match code {
        5120 | 5121 => Some(1),
        5122 | 5123 => Some(2),
        5125 | 5126 => Some(4),
        _ => None,
    }
}

fn validate_accessors(
    root: &BTreeMap<String, JsonValue>,
    views: &[BufferView],
) -> Result<Vec<Accessor>, AdmissionError> {
    let mut out = Vec::new();
    for raw in opt_array(root, "accessors")? {
        let obj = raw.as_object().ok_or(AdmissionError::InvalidBufferBounds(
            "accessor must be object",
        ))?;
        if obj.contains_key("sparse") {
            return Err(AdmissionError::InvalidBufferBounds(
                "sparse accessors not supported",
            ));
        }
        let view_index = obj.get("bufferView").and_then(JsonValue::as_usize).ok_or(
            AdmissionError::InvalidBufferBounds("accessor missing bufferView"),
        )?;
        let view = *views
            .get(view_index)
            .ok_or(AdmissionError::InvalidBufferBounds(
                "accessor bufferView out of bounds",
            ))?;
        let byte_offset = obj
            .get("byteOffset")
            .and_then(JsonValue::as_usize)
            .unwrap_or(0);
        let component_type = obj
            .get("componentType")
            .and_then(JsonValue::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .ok_or(AdmissionError::InvalidBufferBounds("invalid componentType"))?;
        let comp_bytes = component_size(component_type).ok_or(
            AdmissionError::InvalidBufferBounds("unsupported componentType"),
        )?;
        let kind_str = obj
            .get("type")
            .and_then(JsonValue::as_str)
            .ok_or(AdmissionError::InvalidBufferBounds("missing accessor type"))?;
        let kind = AccessorKind::parse(kind_str)
            .ok_or(AdmissionError::InvalidBufferBounds("invalid accessor type"))?;
        let count = obj.get("count").and_then(JsonValue::as_usize).ok_or(
            AdmissionError::InvalidBufferBounds("missing accessor count"),
        )?;
        if count == 0 {
            return Err(AdmissionError::InvalidBufferBounds(
                "accessor count must be > 0",
            ));
        }
        if !byte_offset.is_multiple_of(comp_bytes)
            || !(view.offset + byte_offset).is_multiple_of(comp_bytes)
        {
            return Err(AdmissionError::InvalidBufferBounds(
                "accessor alignment violation",
            ));
        }
        let elem_size = kind.components() * comp_bytes;
        let byte_stride = view.stride.unwrap_or(elem_size);
        if byte_stride < elem_size {
            return Err(AdmissionError::InvalidBufferBounds(
                "stride smaller than element",
            ));
        }
        let span = byte_stride
            .checked_mul(count - 1)
            .and_then(|s| s.checked_add(elem_size))
            .and_then(|s| s.checked_add(byte_offset))
            .ok_or(AdmissionError::InvalidBufferBounds(
                "accessor span overflow",
            ))?;
        if span > view.length {
            return Err(AdmissionError::InvalidBufferBounds(
                "accessor exceeds bufferView",
            ));
        }
        out.push(Accessor {
            view_index,
            byte_offset: view.offset + byte_offset,
            component_type,
            count,
            kind,
            byte_stride,
            elem_size,
        });
    }
    Ok(out)
}

fn validate_images(
    root: &BTreeMap<String, JsonValue>,
    views: &[BufferView],
    bin_chunk: &[u8],
    limits: &AdmissionLimits,
) -> Result<Vec<image::ImageInfo>, AdmissionError> {
    let raw_images = opt_array(root, "images")?;
    if raw_images.len() > limits.max_images {
        return Err(AdmissionError::LimitExceeded("image count exceeds limit"));
    }
    let mut out = Vec::with_capacity(raw_images.len());
    for raw in raw_images {
        let obj = raw
            .as_object()
            .ok_or(AdmissionError::InvalidImage("image must be object"))?;
        if obj.contains_key("uri") {
            return Err(AdmissionError::ExternalUriNotAllowed);
        }
        let view_idx = obj
            .get("bufferView")
            .and_then(JsonValue::as_usize)
            .ok_or(AdmissionError::InvalidImage("image missing bufferView"))?;
        let view = *views.get(view_idx).ok_or(AdmissionError::InvalidImage(
            "image bufferView out of bounds",
        ))?;
        let mime = obj
            .get("mimeType")
            .and_then(JsonValue::as_str)
            .ok_or(AdmissionError::InvalidImage("image missing mimeType"))?;
        let payload = bin_chunk
            .get(view.offset..view.offset + view.length)
            .ok_or(AdmissionError::InvalidImage(
                "image slice out of BIN bounds",
            ))?;
        let info = match mime {
            "image/png" => inspect_png(payload).ok_or(AdmissionError::InvalidImage(
                "invalid PNG header or IHDR CRC",
            ))?,
            "image/jpeg" => inspect_jpeg(payload)
                .ok_or(AdmissionError::InvalidImage("invalid JPEG SOF header"))?,
            _ => return Err(AdmissionError::InvalidImage("unsupported image mimeType")),
        };
        if info.width > limits.max_image_dim || info.height > limits.max_image_dim {
            return Err(AdmissionError::OversizedTexture {
                decoded_bytes: info.decoded_rgba_bytes().unwrap_or(u64::MAX),
                limit: limits.max_decoded_texture_bytes,
            });
        }
        out.push(info);
    }
    Ok(out)
}

fn validate_samplers(root: &BTreeMap<String, JsonValue>) -> Result<usize, AdmissionError> {
    let raw_samplers = opt_array(root, "samplers")?;
    for raw in raw_samplers {
        let obj = raw.as_object().ok_or(AdmissionError::InvalidSampler)?;
        if let Some(mag) = obj.get("magFilter") {
            let code = mag.as_u64().ok_or(AdmissionError::InvalidSampler)?;
            if !matches!(code, 9728 | 9729) {
                return Err(AdmissionError::InvalidSampler);
            }
        }
        if let Some(min) = obj.get("minFilter") {
            let code = min.as_u64().ok_or(AdmissionError::InvalidSampler)?;
            if !matches!(code, 9728 | 9729 | 9984..=9987) {
                return Err(AdmissionError::InvalidSampler);
            }
        }
        for key in ["wrapS", "wrapT"] {
            if let Some(wrap) = obj.get(key) {
                let code = wrap.as_u64().ok_or(AdmissionError::InvalidSampler)?;
                if !matches!(code, 33071 | 33648 | 10497) {
                    return Err(AdmissionError::InvalidSampler);
                }
            }
        }
    }
    Ok(raw_samplers.len())
}

fn validate_textures(
    root: &BTreeMap<String, JsonValue>,
    images: &[image::ImageInfo],
    sampler_count: usize,
    limits: &AdmissionLimits,
) -> Result<Vec<usize>, AdmissionError> {
    let raw_textures = opt_array(root, "textures")?;
    if raw_textures.len() > limits.max_textures {
        return Err(AdmissionError::LimitExceeded("texture count exceeds limit"));
    }
    let mut sources = Vec::with_capacity(raw_textures.len());
    for raw in raw_textures {
        let obj = raw
            .as_object()
            .ok_or(AdmissionError::InvalidMaterial("texture must be object"))?;
        let source = obj
            .get("source")
            .and_then(JsonValue::as_usize)
            .ok_or(AdmissionError::InvalidMaterial("texture missing source"))?;
        if source >= images.len() {
            return Err(AdmissionError::InvalidMaterial(
                "texture source out of bounds",
            ));
        }
        if let Some(sampler) = obj.get("sampler") {
            let idx = sampler.as_usize().ok_or(AdmissionError::InvalidSampler)?;
            if idx >= sampler_count {
                return Err(AdmissionError::InvalidSampler);
            }
        }
        sources.push(source);
    }
    Ok(sources)
}

fn validate_materials(
    root: &BTreeMap<String, JsonValue>,
    texture_sources: &[usize],
    images: &[image::ImageInfo],
    limits: &AdmissionLimits,
) -> Result<Vec<MaterialSlot>, AdmissionError> {
    let raw_materials = opt_array(root, "materials")?;
    if raw_materials.len() > limits.max_materials {
        return Err(AdmissionError::LimitExceeded(
            "material count exceeds limit",
        ));
    }
    let mut out = Vec::with_capacity(raw_materials.len());
    for (idx, raw) in raw_materials.iter().enumerate() {
        let obj = raw
            .as_object()
            .ok_or(AdmissionError::InvalidMaterial("material must be object"))?;
        let name = obj.get("name").and_then(JsonValue::as_str).map_or_else(
            || format!("material-{idx}"),
            |s| s.chars().take(64).collect(),
        );
        let alpha_mode = match obj.get("alphaMode").and_then(JsonValue::as_str) {
            None | Some("OPAQUE") => AlphaMode::Opaque,
            Some("MASK") => AlphaMode::Mask,
            Some("BLEND") => AlphaMode::Blend,
            Some(_) => return Err(AdmissionError::InvalidMaterial("unknown alphaMode")),
        };
        let alpha_cutoff = match obj.get("alphaCutoff") {
            Some(v) => read_unit_f32(v, "alphaCutoff")?,
            None => 0.5,
        };
        let double_sided = match obj.get("doubleSided") {
            Some(v) => v
                .as_bool()
                .ok_or(AdmissionError::InvalidMaterial("doubleSided must be bool"))?,
            None => false,
        };
        let pbr = obj
            .get("pbrMetallicRoughness")
            .and_then(JsonValue::as_object);
        let base_color_factor = match pbr.and_then(|p| p.get("baseColorFactor")) {
            Some(v) => read_unit_vec4(v, "baseColorFactor")?,
            None => [1.0, 1.0, 1.0, 1.0],
        };
        let metallic_factor = match pbr.and_then(|p| p.get("metallicFactor")) {
            Some(v) => read_unit_f32(v, "metallicFactor")?,
            None => 1.0,
        };
        let roughness_factor = match pbr.and_then(|p| p.get("roughnessFactor")) {
            Some(v) => read_unit_f32(v, "roughnessFactor")?,
            None => 1.0,
        };
        let emissive_factor = match obj.get("emissiveFactor") {
            Some(v) => read_unit_vec3(v, "emissiveFactor")?,
            None => [0.0, 0.0, 0.0],
        };
        let base_color_texture = parse_tex_slot(
            pbr.and_then(|p| p.get("baseColorTexture")),
            texture_sources,
            images,
            ColorSpace::Srgb,
            "RGBA (sRGB color + linear alpha)",
        )?;
        let metallic_roughness_texture = parse_tex_slot(
            pbr.and_then(|p| p.get("metallicRoughnessTexture")),
            texture_sources,
            images,
            ColorSpace::Linear,
            "G=roughness, B=metalness",
        )?;
        let normal_obj = obj.get("normalTexture");
        let normal_texture = parse_tex_slot(
            normal_obj,
            texture_sources,
            images,
            ColorSpace::Linear,
            "RGB tangent-space +Y",
        )?;
        let normal_scale = match normal_obj
            .and_then(JsonValue::as_object)
            .and_then(|o| o.get("scale"))
        {
            Some(v) => {
                let s = v.as_f64().ok_or(AdmissionError::InvalidMaterial(
                    "normalTexture.scale must be number",
                ))?;
                if !s.is_finite() || s < 0.0 {
                    return Err(AdmissionError::InvalidMaterial(
                        "invalid normalTexture.scale",
                    ));
                }
                s as f32
            }
            None => 1.0,
        };
        let occ_obj = obj.get("occlusionTexture");
        let occlusion_texture = parse_tex_slot(
            occ_obj,
            texture_sources,
            images,
            ColorSpace::Linear,
            "R=occlusion",
        )?;
        let occlusion_strength = match occ_obj
            .and_then(JsonValue::as_object)
            .and_then(|o| o.get("strength"))
        {
            Some(v) => read_unit_f32(v, "occlusionTexture.strength")?,
            None => 1.0,
        };
        let emissive_texture = parse_tex_slot(
            obj.get("emissiveTexture"),
            texture_sources,
            images,
            ColorSpace::Srgb,
            "RGB (sRGB emissive)",
        )?;
        out.push(MaterialSlot {
            name,
            alpha_mode,
            alpha_cutoff,
            double_sided,
            base_color_factor,
            metallic_factor,
            roughness_factor,
            emissive_factor,
            base_color_texture,
            metallic_roughness_texture,
            normal_texture,
            normal_scale,
            occlusion_texture,
            occlusion_strength,
            emissive_texture,
        });
    }
    Ok(out)
}

fn parse_tex_slot(
    raw: Option<&JsonValue>,
    texture_sources: &[usize],
    images: &[image::ImageInfo],
    color_space: ColorSpace,
    channels: &'static str,
) -> Result<Option<TextureSlot>, AdmissionError> {
    let Some(val) = raw else {
        return Ok(None);
    };
    let obj = val.as_object().ok_or(AdmissionError::InvalidMaterial(
        "texture info must be object",
    ))?;
    let tex_index =
        obj.get("index")
            .and_then(JsonValue::as_usize)
            .ok_or(AdmissionError::InvalidMaterial(
                "texture info missing index",
            ))?;
    let image_index = *texture_sources
        .get(tex_index)
        .ok_or(AdmissionError::InvalidMaterial(
            "texture index out of bounds",
        ))?;
    let info = images[image_index];
    Ok(Some(TextureSlot {
        texture_index: tex_index,
        image_index,
        width: info.width,
        height: info.height,
        color_space,
        channels,
    }))
}

struct MeshStats {
    mesh_count: usize,
    primitive_count: usize,
    vertex_count: usize,
    triangle_count: usize,
    min_m: [f32; 3],
    max_m: [f32; 3],
}

fn validate_meshes(
    root: &BTreeMap<String, JsonValue>,
    accessors: &[Accessor],
    bin_chunk: &[u8],
    material_count: usize,
    limits: &AdmissionLimits,
) -> Result<MeshStats, AdmissionError> {
    let raw_meshes = opt_array(root, "meshes")?;
    if raw_meshes.is_empty() {
        return Err(AdmissionError::InvalidBufferBounds(
            "asset must contain at least one mesh",
        ));
    }
    if raw_meshes.len() > limits.max_meshes {
        return Err(AdmissionError::LimitExceeded("mesh count exceeds limit"));
    }
    let mut primitive_count = 0usize;
    let mut vertex_count = 0usize;
    let mut triangle_count = 0usize;
    let mut min_m = [f32::INFINITY; 3];
    let mut max_m = [f32::NEG_INFINITY; 3];

    for raw in raw_meshes {
        let obj = raw
            .as_object()
            .ok_or(AdmissionError::InvalidBufferBounds("mesh must be object"))?;
        if !limits.allow_animation
            && obj
                .get("weights")
                .and_then(JsonValue::as_array)
                .is_some_and(|a| !a.is_empty())
        {
            return Err(AdmissionError::AnimationNotAllowed);
        }
        let prims = obj.get("primitives").and_then(JsonValue::as_array).ok_or(
            AdmissionError::InvalidBufferBounds("mesh missing primitives"),
        )?;
        for prim in prims {
            primitive_count += 1;
            if primitive_count > limits.max_primitives {
                return Err(AdmissionError::LimitExceeded(
                    "primitive count exceeds limit",
                ));
            }
            let pobj = prim.as_object().ok_or(AdmissionError::InvalidBufferBounds(
                "primitive must be object",
            ))?;
            if !limits.allow_animation
                && pobj
                    .get("targets")
                    .and_then(JsonValue::as_array)
                    .is_some_and(|a| !a.is_empty())
            {
                return Err(AdmissionError::AnimationNotAllowed);
            }
            let mode = pobj.get("mode").and_then(JsonValue::as_u64).unwrap_or(4);
            if mode != 4 {
                return Err(AdmissionError::InvalidBufferBounds(
                    "only TRIANGLES primitive mode allowed",
                ));
            }
            if let Some(mat) = pobj.get("material") {
                let idx = mat.as_usize().ok_or(AdmissionError::InvalidMaterial(
                    "invalid primitive material index",
                ))?;
                if idx >= material_count {
                    return Err(AdmissionError::InvalidMaterial(
                        "primitive material out of bounds",
                    ));
                }
            }
            let attrs = pobj
                .get("attributes")
                .and_then(JsonValue::as_object)
                .ok_or(AdmissionError::InvalidBufferBounds(
                    "primitive missing attributes",
                ))?;
            let pos_idx = attrs.get("POSITION").and_then(JsonValue::as_usize).ok_or(
                AdmissionError::InvalidBufferBounds("primitive missing POSITION"),
            )?;
            let pos = *accessors
                .get(pos_idx)
                .ok_or(AdmissionError::InvalidBufferBounds(
                    "POSITION accessor out of bounds",
                ))?;
            if pos.kind != AccessorKind::Vec3 || pos.component_type != 5126 {
                return Err(AdmissionError::InvalidBufferBounds(
                    "POSITION must be VEC3 f32",
                ));
            }
            vertex_count = vertex_count
                .checked_add(pos.count)
                .ok_or(AdmissionError::LimitExceeded("vertex count overflow"))?;
            if vertex_count > limits.max_vertices {
                return Err(AdmissionError::LimitExceeded("vertex count exceeds limit"));
            }
            scan_position_bounds(pos, bin_chunk, &mut min_m, &mut max_m)?;

            for (name, val) in attrs {
                let idx = val.as_usize().ok_or(AdmissionError::InvalidBufferBounds(
                    "attribute accessor index invalid",
                ))?;
                let acc = *accessors
                    .get(idx)
                    .ok_or(AdmissionError::InvalidBufferBounds(
                        "attribute accessor out of bounds",
                    ))?;
                if acc.count != pos.count {
                    return Err(AdmissionError::InvalidBufferBounds(
                        "attribute count mismatch",
                    ));
                }
                if name == "TANGENT"
                    && (acc.kind != AccessorKind::Vec4 || acc.component_type != 5126)
                {
                    return Err(AdmissionError::InvalidBufferBounds(
                        "TANGENT must be VEC4 f32",
                    ));
                }
            }

            let tris = if let Some(idx_val) = pobj.get("indices") {
                let idx = idx_val
                    .as_usize()
                    .ok_or(AdmissionError::InvalidBufferBounds(
                        "invalid indices accessor",
                    ))?;
                let acc = *accessors
                    .get(idx)
                    .ok_or(AdmissionError::InvalidBufferBounds(
                        "indices accessor out of bounds",
                    ))?;
                if acc.kind != AccessorKind::Scalar
                    || !matches!(acc.component_type, 5121 | 5123 | 5125)
                {
                    return Err(AdmissionError::InvalidBufferBounds(
                        "indices must be unsigned scalar",
                    ));
                }
                if !acc.count.is_multiple_of(3) {
                    return Err(AdmissionError::InvalidBufferBounds(
                        "triangle index count not multiple of 3",
                    ));
                }
                validate_indices(acc, bin_chunk, pos.count)?;
                acc.count / 3
            } else {
                if !pos.count.is_multiple_of(3) {
                    return Err(AdmissionError::InvalidBufferBounds(
                        "unindexed vertex count not multiple of 3",
                    ));
                }
                pos.count / 3
            };
            triangle_count = triangle_count
                .checked_add(tris)
                .ok_or(AdmissionError::LimitExceeded("triangle count overflow"))?;
            if triangle_count > limits.max_triangles {
                return Err(AdmissionError::LimitExceeded(
                    "triangle count exceeds limit",
                ));
            }
        }
    }

    if min_m.iter().chain(&max_m).any(|v| !v.is_finite()) {
        return Err(AdmissionError::NonFiniteGeometry);
    }
    Ok(MeshStats {
        mesh_count: raw_meshes.len(),
        primitive_count,
        vertex_count,
        triangle_count,
        min_m,
        max_m,
    })
}

fn scan_position_bounds(
    pos: Accessor,
    bin_chunk: &[u8],
    min_m: &mut [f32; 3],
    max_m: &mut [f32; 3],
) -> Result<(), AdmissionError> {
    let _ = pos.view_index;
    let _ = pos.elem_size;
    for i in 0..pos.count {
        let base = pos.byte_offset + i * pos.byte_stride;
        for axis in 0..3 {
            let off = base + axis * 4;
            let raw: [u8; 4] = bin_chunk
                .get(off..off + 4)
                .ok_or(AdmissionError::InvalidBufferBounds(
                    "POSITION read out of bounds",
                ))?
                .try_into()
                .map_err(|_| AdmissionError::InvalidBufferBounds("POSITION slice error"))?;
            let val = f32::from_le_bytes(raw);
            if !val.is_finite() {
                return Err(AdmissionError::NonFiniteGeometry);
            }
            if val < min_m[axis] {
                min_m[axis] = val;
            }
            if val > max_m[axis] {
                max_m[axis] = val;
            }
        }
    }
    Ok(())
}

fn validate_indices(
    acc: Accessor,
    bin_chunk: &[u8],
    vertex_count: usize,
) -> Result<(), AdmissionError> {
    for i in 0..acc.count {
        let off = acc.byte_offset + i * acc.byte_stride;
        let idx = match acc.component_type {
            5121 => usize::from(
                *bin_chunk
                    .get(off)
                    .ok_or(AdmissionError::InvalidBufferBounds("u8 index OOB"))?,
            ),
            5123 => {
                let raw: [u8; 2] = bin_chunk
                    .get(off..off + 2)
                    .ok_or(AdmissionError::InvalidBufferBounds("u16 index OOB"))?
                    .try_into()
                    .map_err(|_| AdmissionError::InvalidBufferBounds("u16 slice"))?;
                usize::from(u16::from_le_bytes(raw))
            }
            5125 => {
                let raw: [u8; 4] = bin_chunk
                    .get(off..off + 4)
                    .ok_or(AdmissionError::InvalidBufferBounds("u32 index OOB"))?
                    .try_into()
                    .map_err(|_| AdmissionError::InvalidBufferBounds("u32 slice"))?;
                u32::from_le_bytes(raw) as usize
            }
            _ => return Err(AdmissionError::InvalidBufferBounds("bad index type")),
        };
        if idx >= vertex_count {
            return Err(AdmissionError::InvalidBufferBounds(
                "vertex index out of bounds",
            ));
        }
    }
    Ok(())
}

fn validate_nodes(
    root: &BTreeMap<String, JsonValue>,
    mesh_count: usize,
    limits: &AdmissionLimits,
) -> Result<usize, AdmissionError> {
    let raw_nodes = opt_array(root, "nodes")?;
    if raw_nodes.len() > limits.max_nodes {
        return Err(AdmissionError::LimitExceeded("node count exceeds limit"));
    }
    let mut children_list: Vec<Vec<usize>> = Vec::with_capacity(raw_nodes.len());
    let mut parent_count = vec![0usize; raw_nodes.len()];

    for raw in raw_nodes {
        let obj = raw
            .as_object()
            .ok_or(AdmissionError::InvalidNodeHierarchy("node must be object"))?;
        if !limits.allow_animation && obj.contains_key("skin") {
            return Err(AdmissionError::AnimationNotAllowed);
        }
        if let Some(mesh) = obj.get("mesh") {
            let idx = mesh
                .as_usize()
                .ok_or(AdmissionError::InvalidNodeHierarchy("invalid node.mesh"))?;
            if idx >= mesh_count {
                return Err(AdmissionError::InvalidNodeHierarchy(
                    "node.mesh out of bounds",
                ));
            }
        }
        check_node_transform(obj)?;
        let mut kids = Vec::new();
        if let Some(children) = obj.get("children") {
            let arr = children
                .as_array()
                .ok_or(AdmissionError::InvalidNodeHierarchy(
                    "children must be array",
                ))?;
            for c in arr {
                let idx = c
                    .as_usize()
                    .ok_or(AdmissionError::InvalidNodeHierarchy("invalid child index"))?;
                if idx >= raw_nodes.len() {
                    return Err(AdmissionError::InvalidNodeHierarchy(
                        "child index out of bounds",
                    ));
                }
                parent_count[idx] += 1;
                if parent_count[idx] > 1 {
                    return Err(AdmissionError::InvalidNodeHierarchy(
                        "node has multiple parents",
                    ));
                }
                kids.push(idx);
            }
        }
        children_list.push(kids);
    }

    // Cycle detection via 3-color DFS (0 = unvisited, 1 = active, 2 = done).
    let mut state = vec![0u8; raw_nodes.len()];
    for start in 0..raw_nodes.len() {
        if state[start] != 0 {
            continue;
        }
        let mut stack = vec![(start, 0usize)];
        state[start] = 1;
        while let Some((node, next_child)) = stack.last_mut() {
            let current = *node;
            if *next_child < children_list[current].len() {
                let child = children_list[current][*next_child];
                *next_child += 1;
                if state[child] == 1 {
                    return Err(AdmissionError::InvalidNodeHierarchy(
                        "cycle in node hierarchy",
                    ));
                }
                if state[child] == 0 {
                    state[child] = 1;
                    stack.push((child, 0));
                }
            } else {
                state[current] = 2;
                stack.pop();
            }
        }
    }
    Ok(raw_nodes.len())
}

fn check_node_transform(obj: &BTreeMap<String, JsonValue>) -> Result<(), AdmissionError> {
    let has_matrix = obj.contains_key("matrix");
    let has_trs = obj.contains_key("translation")
        || obj.contains_key("rotation")
        || obj.contains_key("scale");
    if has_matrix && has_trs {
        return Err(AdmissionError::InvalidNodeHierarchy(
            "node cannot specify both matrix and TRS",
        ));
    }
    if let Some(m) = obj.get("matrix") {
        let arr = m.as_array().ok_or(AdmissionError::NonFiniteTransform)?;
        if arr.len() != 16
            || arr
                .iter()
                .any(|v| v.as_f64().is_none_or(|n| !n.is_finite()))
        {
            return Err(AdmissionError::NonFiniteTransform);
        }
    }
    if let Some(t) = obj.get("translation") {
        let arr = t.as_array().ok_or(AdmissionError::NonFiniteTransform)?;
        if arr.len() != 3
            || arr
                .iter()
                .any(|v| v.as_f64().is_none_or(|n| !n.is_finite()))
        {
            return Err(AdmissionError::NonFiniteTransform);
        }
    }
    if let Some(r) = obj.get("rotation") {
        let arr = r.as_array().ok_or(AdmissionError::NonFiniteTransform)?;
        if arr.len() != 4 {
            return Err(AdmissionError::NonFiniteTransform);
        }
        let mut norm_sq = 0.0f64;
        for v in arr {
            let n = v.as_f64().ok_or(AdmissionError::NonFiniteTransform)?;
            if !n.is_finite() {
                return Err(AdmissionError::NonFiniteTransform);
            }
            norm_sq += n * n;
        }
        if !(0.98..=1.02).contains(&norm_sq) {
            return Err(AdmissionError::NonFiniteTransform);
        }
    }
    if let Some(s) = obj.get("scale") {
        let arr = s.as_array().ok_or(AdmissionError::NonFiniteTransform)?;
        if arr.len() != 3
            || arr
                .iter()
                .any(|v| v.as_f64().is_none_or(|n| !n.is_finite() || n.abs() < 1e-6))
        {
            return Err(AdmissionError::NonFiniteTransform);
        }
    }
    Ok(())
}

fn metres_to_bounds_cm(min_m: [f32; 3], max_m: [f32; 3]) -> Result<Bounds, AdmissionError> {
    const F32_CM_EPS: f64 = 1e-4;
    let mut min = [0i32; 3];
    let mut max = [0i32; 3];
    for i in 0..3 {
        let lo = (f64::from(min_m[i]) * 100.0 + F32_CM_EPS).floor();
        let hi = (f64::from(max_m[i]) * 100.0 - F32_CM_EPS).ceil().max(lo);
        if !lo.is_finite()
            || !hi.is_finite()
            || lo < f64::from(i32::MIN)
            || hi > f64::from(i32::MAX)
        {
            return Err(AdmissionError::NonFiniteGeometry);
        }
        min[i] = lo as i32;
        max[i] = hi as i32;
    }
    Ok(Bounds { min, max })
}

fn opt_array<'a>(
    root: &'a BTreeMap<String, JsonValue>,
    key: &'static str,
) -> Result<&'a [JsonValue], AdmissionError> {
    match root.get(key) {
        None => Ok(&[]),
        Some(v) => v
            .as_array()
            .ok_or(AdmissionError::InvalidChunk("expected JSON array")),
    }
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Result<u32, AdmissionError> {
    let raw: [u8; 4] = bytes
        .get(offset..offset + 4)
        .ok_or(AdmissionError::InvalidHeader("short read"))?
        .try_into()
        .map_err(|_| AdmissionError::InvalidHeader("u32 slice"))?;
    Ok(u32::from_le_bytes(raw))
}

fn read_unit_f32(val: &JsonValue, _name: &'static str) -> Result<f32, AdmissionError> {
    let n = val.as_f64().ok_or(AdmissionError::InvalidMaterial(
        "expected numeric material factor",
    ))?;
    if !n.is_finite() || !(0.0..=1.0).contains(&n) {
        return Err(AdmissionError::InvalidMaterial(
            "material factor outside [0, 1]",
        ));
    }
    Ok(n as f32)
}

fn read_unit_vec3(val: &JsonValue, name: &'static str) -> Result<[f32; 3], AdmissionError> {
    let arr = val.as_array().ok_or(AdmissionError::InvalidMaterial(
        "expected vec3 material factor",
    ))?;
    if arr.len() != 3 {
        return Err(AdmissionError::InvalidMaterial("expected 3 components"));
    }
    Ok([
        read_unit_f32(&arr[0], name)?,
        read_unit_f32(&arr[1], name)?,
        read_unit_f32(&arr[2], name)?,
    ])
}

fn read_unit_vec4(val: &JsonValue, name: &'static str) -> Result<[f32; 4], AdmissionError> {
    let arr = val.as_array().ok_or(AdmissionError::InvalidMaterial(
        "expected vec4 material factor",
    ))?;
    if arr.len() != 4 {
        return Err(AdmissionError::InvalidMaterial("expected 4 components"));
    }
    Ok([
        read_unit_f32(&arr[0], name)?,
        read_unit_f32(&arr[1], name)?,
        read_unit_f32(&arr[2], name)?,
        read_unit_f32(&arr[3], name)?,
    ])
}

/// Pure-Rust FIPS 180-4 SHA-256 hex digest for content-addressed asset receipts.
pub fn sha256_hex(input: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a_2f98,
        0x7137_4491,
        0xb5c0_fbcf,
        0xe9b5_dba5,
        0x3956_c25b,
        0x59f1_11f1,
        0x923f_82a4,
        0xab1c_5ed5,
        0xd807_aa98,
        0x1283_5b01,
        0x2431_85be,
        0x550c_7dc3,
        0x72be_5d74,
        0x80de_b1fe,
        0x9bdc_06a7,
        0xc19b_f174,
        0xe49b_69c1,
        0xefbe_4786,
        0x0fc1_9dc6,
        0x240c_a1cc,
        0x2de9_2c6f,
        0x4a74_84aa,
        0x5cb0_a9dc,
        0x76f9_88da,
        0x983e_5152,
        0xa831_c66d,
        0xb003_27c8,
        0xbf59_7fc7,
        0xc6e0_0bf3,
        0xd5a7_9147,
        0x06ca_6351,
        0x1429_2967,
        0x27b7_0a85,
        0x2e1b_2138,
        0x4d2c_6dfc,
        0x5338_0d13,
        0x650a_7354,
        0x766a_0abb,
        0x81c2_c92e,
        0x9272_2c85,
        0xa2bf_e8a1,
        0xa81a_664b,
        0xc24b_8b70,
        0xc76c_51a3,
        0xd192_e819,
        0xd699_0624,
        0xf40e_3585,
        0x106a_a070,
        0x19a4_c116,
        0x1e37_6c08,
        0x2748_774c,
        0x34b0_bcb5,
        0x391c_0cb3,
        0x4ed8_aa4a,
        0x5b9c_ca4f,
        0x682e_6ff3,
        0x748f_82ee,
        0x78a5_636f,
        0x84c8_7814,
        0x8cc7_0208,
        0x90be_fffa,
        0xa450_6ceb,
        0xbef9_a3f7,
        0xc671_78f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];
    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((input.len() + 9).div_ceil(64) * 64);
    padded.extend_from_slice(input);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for block in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        let delta = [a, b, c, d, e, f, g, hh];
        for (slot, add) in h.iter_mut().zip(delta) {
            *slot = slot.wrapping_add(add);
        }
    }
    let mut hex = String::with_capacity(64);
    for word in h {
        hex.push_str(&format!("{word:08x}"));
    }
    hex
}
