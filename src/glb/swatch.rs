//! Deterministic synthetic shelter/signal material swatch GLB builder and channel witness.
//!
//! Synthesizes self-contained glTF 2.0 GLBs on the fly with identical geometry
//! matching `SignalView::COLLISION` (0.40 x 1.50 x 0.60 m in Y-up glTF metres)
//! and isolated material channels to witness normative glTF 2.0 material semantics:
//! - sRGB baseColor and emissive textures vs linear data maps
//! - metallicRoughness: G = roughness, B = metalness (R unused / deliberately distinct)
//! - occlusion: R = occlusion (G/B deliberately distinct)
//! - tangent-space normal: +Y convention vs inverted -Y negative control
//! - alpha MASK cutout vs OPAQUE

use crate::glb::image::encode_rgba_png;

/// Isolated material variants sharing identical shelter-signal geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwatchVariant {
    BaseColorOnly,
    MetallicRoughness,
    NormalMap,
    Occlusion,
    Emissive,
    AlphaMask,
}

impl SwatchVariant {
    pub const ALL: [Self; 6] = [
        Self::BaseColorOnly,
        Self::MetallicRoughness,
        Self::NormalMap,
        Self::Occlusion,
        Self::Emissive,
        Self::AlphaMask,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::BaseColorOnly => "base-color-only",
            Self::MetallicRoughness => "metallic-roughness-gb",
            Self::NormalMap => "normal-tangent-plus-y",
            Self::Occlusion => "occlusion-r",
            Self::Emissive => "emissive-srgb",
            Self::AlphaMask => "alpha-mask",
        }
    }
}

/// Measured scalar response under neutral directional light to verify channel decoding.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChannelResponse {
    pub linear_base_r: f32,
    pub roughness: f32,
    pub metalness: f32,
    pub occlusion: f32,
    pub normal_dot_light: f32,
    pub emissive_linear_r: f32,
    pub alpha_pass_fraction: f32,
}

/// Exact IEC 61966-2-1 sRGB byte to linear conversion.
pub fn srgb_byte_to_linear(byte: u8) -> f32 {
    let c = f32::from(byte) / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// Evaluate expected glTF 2.0 material response vs common misinterpretation controls.
pub fn evaluate_normative_response(
    base_srgb_byte: u8,
    mr_rgb: [u8; 3],
    occ_rgb: [u8; 3],
    normal_rgb: [u8; 3],
    emissive_srgb_byte: u8,
    alpha_bytes: &[u8],
    alpha_cutoff: f32,
) -> ChannelResponse {
    let linear_base_r = srgb_byte_to_linear(base_srgb_byte);
    // Spec: roughness is G, metalness is B (linear).
    let roughness = f32::from(mr_rgb[1]) / 255.0;
    let metalness = f32::from(mr_rgb[2]) / 255.0;
    // Spec: occlusion is R (linear).
    let occlusion = f32::from(occ_rgb[0]) / 255.0;
    // Spec: tangent-space normal +Y convention.
    let nx = (f32::from(normal_rgb[0]) / 255.0) * 2.0 - 1.0;
    let ny = (f32::from(normal_rgb[1]) / 255.0) * 2.0 - 1.0;
    let nz = (f32::from(normal_rgb[2]) / 255.0) * 2.0 - 1.0;
    let inv_len = 1.0 / (nx * nx + ny * ny + nz * nz).sqrt().max(1e-6);
    // Neutral light tilted slightly above (+Y) and in front (+Z): (0, 0.5, 0.8660254).
    let normal_dot_light = ((ny * inv_len) * 0.5 + (nz * inv_len) * 0.866_025_4).max(0.0);
    let emissive_linear_r = srgb_byte_to_linear(emissive_srgb_byte);
    let passed = alpha_bytes
        .iter()
        .filter(|&&a| (f32::from(a) / 255.0) >= alpha_cutoff)
        .count();
    let alpha_pass_fraction = if alpha_bytes.is_empty() {
        1.0
    } else {
        passed as f32 / alpha_bytes.len() as f32
    };
    ChannelResponse {
        linear_base_r,
        roughness,
        metalness,
        occlusion,
        normal_dot_light,
        emissive_linear_r,
        alpha_pass_fraction,
    }
}

/// Synthesize a valid self-contained GLB 2.0 for the dock signal swatch variant.
///
/// The box matches `SignalView::COLLISION` exactly:
/// X in `[0.80, 1.20]` m, Y in `[0.00, 1.50]` m, Z in `[2.70, 3.30]` m.
pub fn build_signal_swatch_glb(variant: SwatchVariant) -> Vec<u8> {
    let mut bin = Vec::new();
    let geom = append_signal_box_geometry(&mut bin);

    // Deliberately distinct RGBA swatches (4x4 PNGs) so channel/gamma errors are unmistakable.
    let png_bytes = match variant {
        SwatchVariant::BaseColorOnly => solid_png(4, 4, [188, 128, 64, 255]),
        // R=250 (unused distractor), G=204 (roughness ~0.80), B=51 (metalness ~0.20)
        SwatchVariant::MetallicRoughness => solid_png(4, 4, [250, 204, 51, 255]),
        // Tangent-space +Y tilted normal: (0.0, +0.5, +0.866) -> (128, 191, 238)
        SwatchVariant::NormalMap => solid_png(4, 4, [128, 191, 238, 255]),
        // R=128 (occlusion 0.50), G=255 / B=255 distractors
        SwatchVariant::Occlusion => solid_png(4, 4, [128, 255, 255, 255]),
        // sRGB warm signal beacon emissive
        SwatchVariant::Emissive => solid_png(4, 4, [230, 140, 40, 255]),
        // Top half opaque (A=255), bottom half transparent (A=0) for MASK silhouette
        SwatchVariant::AlphaMask => half_alpha_mask_png(4, 4, [188, 128, 64]),
    };

    let img_offset = align4(&mut bin);
    bin.extend_from_slice(&png_bytes);
    let img_len = png_bytes.len();
    align4(&mut bin);

    let material_json = match variant {
        SwatchVariant::BaseColorOnly => format!(
            r#"{{"name":"{}","pbrMetallicRoughness":{{"baseColorFactor":[1.0,1.0,1.0,1.0],"baseColorTexture":{{"index":0}},"metallicFactor":0.0,"roughnessFactor":1.0}},"alphaMode":"OPAQUE"}}"#,
            variant.name()
        ),
        SwatchVariant::MetallicRoughness => format!(
            r#"{{"name":"{}","pbrMetallicRoughness":{{"baseColorFactor":[0.74,0.50,0.25,1.0],"metallicFactor":1.0,"roughnessFactor":1.0,"metallicRoughnessTexture":{{"index":0}}}},"alphaMode":"OPAQUE"}}"#,
            variant.name()
        ),
        SwatchVariant::NormalMap => format!(
            r#"{{"name":"{}","pbrMetallicRoughness":{{"baseColorFactor":[0.74,0.50,0.25,1.0],"metallicFactor":0.0,"roughnessFactor":0.8}},"normalTexture":{{"index":0,"scale":1.0}},"alphaMode":"OPAQUE"}}"#,
            variant.name()
        ),
        SwatchVariant::Occlusion => format!(
            r#"{{"name":"{}","pbrMetallicRoughness":{{"baseColorFactor":[0.74,0.50,0.25,1.0],"metallicFactor":0.0,"roughnessFactor":0.8}},"occlusionTexture":{{"index":0,"strength":1.0}},"alphaMode":"OPAQUE"}}"#,
            variant.name()
        ),
        SwatchVariant::Emissive => format!(
            r#"{{"name":"{}","pbrMetallicRoughness":{{"baseColorFactor":[0.1,0.1,0.1,1.0],"metallicFactor":0.0,"roughnessFactor":0.9}},"emissiveFactor":[1.0,1.0,1.0],"emissiveTexture":{{"index":0}},"alphaMode":"OPAQUE"}}"#,
            variant.name()
        ),
        SwatchVariant::AlphaMask => format!(
            r#"{{"name":"{}","pbrMetallicRoughness":{{"baseColorFactor":[1.0,1.0,1.0,1.0],"baseColorTexture":{{"index":0}},"metallicFactor":0.0,"roughnessFactor":0.8}},"alphaMode":"MASK","alphaCutoff":0.5,"doubleSided":true}}"#,
            variant.name()
        ),
    };

    let json = format!(
        concat!(
            r#"{{"asset":{{"version":"2.0","generator":"world-reference-swatch-v1"}},"#,
            r#""scene":0,"scenes":[{{"nodes":[0]}}],"#,
            r#""nodes":[{{"name":"dock-signal-housing","mesh":0}}],"#,
            r#""meshes":[{{"name":"signal-box","primitives":[{{"attributes":{{"POSITION":0,"NORMAL":1,"TANGENT":2,"TEXCOORD_0":3}},"indices":4,"material":0}}]}}],"#,
            r#""materials":[{mat}],"#,
            r#""samplers":[{{"magFilter":9729,"minFilter":9987,"wrapS":10497,"wrapT":10497}}],"#,
            r#""textures":[{{"sampler":0,"source":0}}],"#,
            r#""images":[{{"bufferView":5,"mimeType":"image/png"}}],"#,
            r#""buffers":[{{"byteLength":{bin_len}}}],"#,
            r#""bufferViews":["#,
            r#"{{"buffer":0,"byteOffset":{pos_off},"byteLength":{pos_len}}},"#,
            r#"{{"buffer":0,"byteOffset":{nrm_off},"byteLength":{nrm_len}}},"#,
            r#"{{"buffer":0,"byteOffset":{tan_off},"byteLength":{tan_len}}},"#,
            r#"{{"buffer":0,"byteOffset":{uv_off},"byteLength":{uv_len}}},"#,
            r#"{{"buffer":0,"byteOffset":{idx_off},"byteLength":{idx_len}}},"#,
            r#"{{"buffer":0,"byteOffset":{img_off},"byteLength":{img_len}}}],"#,
            r#""accessors":["#,
            r#"{{"bufferView":0,"componentType":5126,"count":24,"type":"VEC3","min":[0.8,0.0,2.7],"max":[1.2,1.5,3.3]}},"#,
            r#"{{"bufferView":1,"componentType":5126,"count":24,"type":"VEC3"}},"#,
            r#"{{"bufferView":2,"componentType":5126,"count":24,"type":"VEC4"}},"#,
            r#"{{"bufferView":3,"componentType":5126,"count":24,"type":"VEC2"}},"#,
            r#"{{"bufferView":4,"componentType":5123,"count":36,"type":"SCALAR"}}]}}"#
        ),
        mat = material_json,
        bin_len = bin.len(),
        pos_off = geom.pos_off,
        pos_len = geom.pos_len,
        nrm_off = geom.nrm_off,
        nrm_len = geom.nrm_len,
        tan_off = geom.tan_off,
        tan_len = geom.tan_len,
        uv_off = geom.uv_off,
        uv_len = geom.uv_len,
        idx_off = geom.idx_off,
        idx_len = geom.idx_len,
        img_off = img_offset,
        img_len = img_len,
    );

    pack_glb(json.as_bytes(), &bin)
}

/// Assemble a spec-compliant GLB v2 container from JSON and BIN payloads.
pub fn pack_glb(json_raw: &[u8], bin_raw: &[u8]) -> Vec<u8> {
    let json_pad = (4 - (json_raw.len() % 4)) % 4;
    let bin_pad = (4 - (bin_raw.len() % 4)) % 4;
    let json_chunk_len = json_raw.len() + json_pad;
    let bin_chunk_len = bin_raw.len() + bin_pad;
    let total_len = 12
        + 8
        + json_chunk_len
        + if bin_raw.is_empty() {
            0
        } else {
            8 + bin_chunk_len
        };

    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(&0x4654_6C67u32.to_le_bytes()); // glTF
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&(total_len as u32).to_le_bytes());

    out.extend_from_slice(&(json_chunk_len as u32).to_le_bytes());
    out.extend_from_slice(&0x4E4F_534Au32.to_le_bytes()); // JSON
    out.extend_from_slice(json_raw);
    out.resize(out.len() + json_pad, b' ');

    if !bin_raw.is_empty() {
        out.extend_from_slice(&(bin_chunk_len as u32).to_le_bytes());
        out.extend_from_slice(&0x004E_4942u32.to_le_bytes()); // BIN\0
        out.extend_from_slice(bin_raw);
        out.resize(out.len() + bin_pad, 0);
    }
    out
}

fn solid_png(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    for _ in 0..(width * height) {
        pixels.extend_from_slice(&rgba);
    }
    encode_rgba_png(width, height, &pixels)
}

fn half_alpha_mask_png(width: u32, height: u32, rgb: [u8; 3]) -> Vec<u8> {
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        let a = if y < height / 2 { 255 } else { 0 };
        for _ in 0..width {
            pixels.extend_from_slice(&[rgb[0], rgb[1], rgb[2], a]);
        }
    }
    encode_rgba_png(width, height, &pixels)
}

struct GeomViews {
    pos_off: usize,
    pos_len: usize,
    nrm_off: usize,
    nrm_len: usize,
    tan_off: usize,
    tan_len: usize,
    uv_off: usize,
    uv_len: usize,
    idx_off: usize,
    idx_len: usize,
}

fn append_signal_box_geometry(bin: &mut Vec<u8>) -> GeomViews {
    let (x0, x1) = (0.80f32, 1.20f32);
    let (y0, y1) = (0.00f32, 1.50f32);
    let (z0, z1) = (2.70f32, 3.30f32);

    // 6 faces x 4 vertices = 24 vertices, 12 triangles = 36 indices.
    type FaceSpec = ([[f32; 3]; 4], [f32; 3], [f32; 4]);
    let faces: [FaceSpec; 6] = [
        // +Z front
        (
            [[x0, y0, z1], [x1, y0, z1], [x1, y1, z1], [x0, y1, z1]],
            [0.0, 0.0, 1.0],
            [1.0, 0.0, 0.0, 1.0],
        ),
        // -Z back
        (
            [[x1, y0, z0], [x0, y0, z0], [x0, y1, z0], [x1, y1, z0]],
            [0.0, 0.0, -1.0],
            [-1.0, 0.0, 0.0, 1.0],
        ),
        // +X right
        (
            [[x1, y0, z1], [x1, y0, z0], [x1, y1, z0], [x1, y1, z1]],
            [1.0, 0.0, 0.0],
            [0.0, 0.0, -1.0, 1.0],
        ),
        // -X left
        (
            [[x0, y0, z0], [x0, y0, z1], [x0, y1, z1], [x0, y1, z0]],
            [-1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 1.0],
        ),
        // +Y top
        (
            [[x0, y1, z1], [x1, y1, z1], [x1, y1, z0], [x0, y1, z0]],
            [0.0, 1.0, 0.0],
            [1.0, 0.0, 0.0, 1.0],
        ),
        // -Y bottom
        (
            [[x0, y0, z0], [x1, y0, z0], [x1, y0, z1], [x0, y0, z1]],
            [0.0, -1.0, 0.0],
            [1.0, 0.0, 0.0, 1.0],
        ),
    ];

    let mut positions = Vec::with_capacity(24 * 12);
    let mut normals = Vec::with_capacity(24 * 12);
    let mut tangents = Vec::with_capacity(24 * 16);
    let mut uvs = Vec::with_capacity(24 * 8);
    let mut indices = Vec::with_capacity(36 * 2);

    let quad_uvs: [[f32; 2]; 4] = [[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]];
    for (face_idx, (corners, normal, tangent)) in faces.iter().enumerate() {
        for (corner, uv) in corners.iter().zip(&quad_uvs) {
            for &c in corner {
                positions.extend_from_slice(&c.to_le_bytes());
            }
            for &n in normal {
                normals.extend_from_slice(&n.to_le_bytes());
            }
            for &t in tangent {
                tangents.extend_from_slice(&t.to_le_bytes());
            }
            for &u in uv {
                uvs.extend_from_slice(&u.to_le_bytes());
            }
        }
        let base = (face_idx * 4) as u16;
        for idx in [base, base + 1, base + 2, base, base + 2, base + 3] {
            indices.extend_from_slice(&idx.to_le_bytes());
        }
    }

    let pos_off = align4(bin);
    bin.extend_from_slice(&positions);
    let nrm_off = align4(bin);
    bin.extend_from_slice(&normals);
    let tan_off = align4(bin);
    bin.extend_from_slice(&tangents);
    let uv_off = align4(bin);
    bin.extend_from_slice(&uvs);
    let idx_off = align4(bin);
    bin.extend_from_slice(&indices);

    GeomViews {
        pos_off,
        pos_len: positions.len(),
        nrm_off,
        nrm_len: normals.len(),
        tan_off,
        tan_len: tangents.len(),
        uv_off,
        uv_len: uvs.len(),
        idx_off,
        idx_len: indices.len(),
    }
}

fn align4(buf: &mut Vec<u8>) -> usize {
    let rem = buf.len() % 4;
    if rem != 0 {
        buf.resize(buf.len() + (4 - rem), 0);
    }
    buf.len()
}
