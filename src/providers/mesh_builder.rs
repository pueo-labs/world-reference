//! Pure-Rust deterministic GLB 2.0 mesh builder for shelter kit providers.
//!
//! Builds self-contained static glTF 2.0 GLBs (Y-up right-handed metres) from
//! declarative box sub-parts and PBR material specifications. Never executes
//! scripts or fetches external resources.

use crate::glb::image::encode_rgba_png;
use crate::glb::swatch::pack_glb;

/// One axis-aligned box sub-part in integer centimetres.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoxPart {
    pub min_cm: [i32; 3],
    pub max_cm: [i32; 3],
    pub material_index: usize,
    pub subdivisions: u32,
}

/// Declarative PBR material parameters encoded into self-contained PNG textures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaterialSpec {
    pub name: String,
    pub base_color_rgb: [u8; 3],
    pub accent_rgb: [u8; 3],
    pub roughness_u8: u8,
    pub metalness_u8: u8,
    pub emissive_rgb: Option<[u8; 3]>,
    pub texture_size: u32,
}

struct PrimBuffers {
    material_index: usize,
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
    vertex_count: usize,
    index_count: usize,
    pos_min: [f32; 3],
    pos_max: [f32; 3],
}

struct ImageSlice {
    offset: usize,
    length: usize,
}

struct MaterialTextures {
    base_tex: usize,
    mr_tex: usize,
    emissive_tex: Option<usize>,
}

/// Synthesize a deterministic, self-contained GLB 2.0 asset from declarative box parts.
pub fn build_multi_part_glb(
    generator: &str,
    node_name: &str,
    parts: &[BoxPart],
    materials: &[MaterialSpec],
) -> Vec<u8> {
    assert!(!parts.is_empty(), "mesh must contain at least one box part");
    assert!(
        !materials.is_empty(),
        "mesh must contain at least one material"
    );

    let mut bin = Vec::new();
    let mut prim_buffers = Vec::new();

    for mat_idx in 0..materials.len() {
        let mut positions = Vec::new();
        let mut normals = Vec::new();
        let mut tangents = Vec::new();
        let mut uvs = Vec::new();
        let mut indices = Vec::new();
        let mut vertex_count = 0usize;
        let mut pos_min = [f32::INFINITY; 3];
        let mut pos_max = [f32::NEG_INFINITY; 3];

        for part in parts.iter().filter(|p| p.material_index == mat_idx) {
            append_subdivided_box(
                part,
                &mut positions,
                &mut normals,
                &mut tangents,
                &mut uvs,
                &mut indices,
                &mut vertex_count,
                &mut pos_min,
                &mut pos_max,
            );
        }

        if vertex_count == 0 {
            continue;
        }

        let pos_off = align4(&mut bin);
        bin.extend_from_slice(&positions);
        let nrm_off = align4(&mut bin);
        bin.extend_from_slice(&normals);
        let tan_off = align4(&mut bin);
        bin.extend_from_slice(&tangents);
        let uv_off = align4(&mut bin);
        bin.extend_from_slice(&uvs);
        let idx_off = align4(&mut bin);
        bin.extend_from_slice(&indices);

        prim_buffers.push(PrimBuffers {
            material_index: mat_idx,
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
            vertex_count,
            index_count: indices.len() / 2,
            pos_min,
            pos_max,
        });
    }

    let mut image_slices = Vec::new();
    let mut mat_textures = Vec::with_capacity(materials.len());

    for mat in materials {
        let size = mat.texture_size.max(2);
        let base_png = patterned_srgb_png(size, mat.base_color_rgb, mat.accent_rgb);
        let base_tex = push_image(&mut bin, &mut image_slices, &base_png);

        // Normative glTF 2.0 metallicRoughness: R unused distractor, G roughness, B metalness.
        let mr_png = solid_rgba_png(size, [250, mat.roughness_u8, mat.metalness_u8, 255]);
        let mr_tex = push_image(&mut bin, &mut image_slices, &mr_png);

        let emissive_tex = mat.emissive_rgb.map(|rgb| {
            let em_png = solid_rgba_png(size, [rgb[0], rgb[1], rgb[2], 255]);
            push_image(&mut bin, &mut image_slices, &em_png)
        });

        mat_textures.push(MaterialTextures {
            base_tex,
            mr_tex,
            emissive_tex,
        });
    }
    align4(&mut bin);

    let mut buffer_views = Vec::new();
    let mut accessors = Vec::new();
    let mut primitives = Vec::new();

    for pb in &prim_buffers {
        let bv_base = buffer_views.len();
        buffer_views.push(format!(
            r#"{{"buffer":0,"byteOffset":{},"byteLength":{}}}"#,
            pb.pos_off, pb.pos_len
        ));
        buffer_views.push(format!(
            r#"{{"buffer":0,"byteOffset":{},"byteLength":{}}}"#,
            pb.nrm_off, pb.nrm_len
        ));
        buffer_views.push(format!(
            r#"{{"buffer":0,"byteOffset":{},"byteLength":{}}}"#,
            pb.tan_off, pb.tan_len
        ));
        buffer_views.push(format!(
            r#"{{"buffer":0,"byteOffset":{},"byteLength":{}}}"#,
            pb.uv_off, pb.uv_len
        ));
        buffer_views.push(format!(
            r#"{{"buffer":0,"byteOffset":{},"byteLength":{}}}"#,
            pb.idx_off, pb.idx_len
        ));

        let acc_base = accessors.len();
        accessors.push(format!(
            r#"{{"bufferView":{},"componentType":5126,"count":{},"type":"VEC3","min":[{:.6},{:.6},{:.6}],"max":[{:.6},{:.6},{:.6}]}}"#,
            bv_base,
            pb.vertex_count,
            pb.pos_min[0],
            pb.pos_min[1],
            pb.pos_min[2],
            pb.pos_max[0],
            pb.pos_max[1],
            pb.pos_max[2],
        ));
        accessors.push(format!(
            r#"{{"bufferView":{},"componentType":5126,"count":{},"type":"VEC3"}}"#,
            bv_base + 1,
            pb.vertex_count
        ));
        accessors.push(format!(
            r#"{{"bufferView":{},"componentType":5126,"count":{},"type":"VEC4"}}"#,
            bv_base + 2,
            pb.vertex_count
        ));
        accessors.push(format!(
            r#"{{"bufferView":{},"componentType":5126,"count":{},"type":"VEC2"}}"#,
            bv_base + 3,
            pb.vertex_count
        ));
        accessors.push(format!(
            r#"{{"bufferView":{},"componentType":5123,"count":{},"type":"SCALAR"}}"#,
            bv_base + 4,
            pb.index_count
        ));

        primitives.push(format!(
            r#"{{"attributes":{{"POSITION":{},"NORMAL":{},"TANGENT":{},"TEXCOORD_0":{}}},"indices":{},"material":{}}}"#,
            acc_base,
            acc_base + 1,
            acc_base + 2,
            acc_base + 3,
            acc_base + 4,
            pb.material_index
        ));
    }

    let mut images_json = Vec::with_capacity(image_slices.len());
    let mut textures_json = Vec::with_capacity(image_slices.len());
    for (idx, slice) in image_slices.iter().enumerate() {
        let bv_idx = buffer_views.len();
        buffer_views.push(format!(
            r#"{{"buffer":0,"byteOffset":{},"byteLength":{}}}"#,
            slice.offset, slice.length
        ));
        images_json.push(format!(
            r#"{{"bufferView":{bv_idx},"mimeType":"image/png"}}"#
        ));
        textures_json.push(format!(r#"{{"sampler":0,"source":{idx}}}"#));
    }

    let mut materials_json = Vec::with_capacity(materials.len());
    for (mat, tex) in materials.iter().zip(&mat_textures) {
        if let Some(em_idx) = tex.emissive_tex {
            materials_json.push(format!(
                r#"{{"name":"{}","pbrMetallicRoughness":{{"baseColorFactor":[1.0,1.0,1.0,1.0],"baseColorTexture":{{"index":{}}},"metallicFactor":1.0,"roughnessFactor":1.0,"metallicRoughnessTexture":{{"index":{}}}}},"emissiveFactor":[1.0,1.0,1.0],"emissiveTexture":{{"index":{}}},"alphaMode":"OPAQUE"}}"#,
                mat.name, tex.base_tex, tex.mr_tex, em_idx
            ));
        } else {
            materials_json.push(format!(
                r#"{{"name":"{}","pbrMetallicRoughness":{{"baseColorFactor":[1.0,1.0,1.0,1.0],"baseColorTexture":{{"index":{}}},"metallicFactor":1.0,"roughnessFactor":1.0,"metallicRoughnessTexture":{{"index":{}}}}},"alphaMode":"OPAQUE"}}"#,
                mat.name, tex.base_tex, tex.mr_tex
            ));
        }
    }

    let json = format!(
        concat!(
            r#"{{"asset":{{"version":"2.0","generator":"{generator}"}},"#,
            r#""scene":0,"scenes":[{{"nodes":[0]}}],"#,
            r#""nodes":[{{"name":"{node_name}","mesh":0}}],"#,
            r#""meshes":[{{"name":"{node_name}-mesh","primitives":[{primitives}]}}],"#,
            r#""materials":[{materials}],"#,
            r#""samplers":[{{"magFilter":9729,"minFilter":9987,"wrapS":10497,"wrapT":10497}}],"#,
            r#""textures":[{textures}],"#,
            r#""images":[{images}],"#,
            r#""buffers":[{{"byteLength":{bin_len}}}],"#,
            r#""bufferViews":[{buffer_views}],"#,
            r#""accessors":[{accessors}]}}"#
        ),
        generator = generator,
        node_name = node_name,
        primitives = primitives.join(","),
        materials = materials_json.join(","),
        textures = textures_json.join(","),
        images = images_json.join(","),
        bin_len = bin.len(),
        buffer_views = buffer_views.join(","),
        accessors = accessors.join(","),
    );

    pack_glb(json.as_bytes(), &bin)
}

#[allow(clippy::too_many_arguments)]
fn append_subdivided_box(
    part: &BoxPart,
    positions: &mut Vec<u8>,
    normals: &mut Vec<u8>,
    tangents: &mut Vec<u8>,
    uvs: &mut Vec<u8>,
    indices: &mut Vec<u8>,
    vertex_count: &mut usize,
    pos_min: &mut [f32; 3],
    pos_max: &mut [f32; 3],
) {
    let x0 = part.min_cm[0] as f32 / 100.0;
    let y0 = part.min_cm[1] as f32 / 100.0;
    let z0 = part.min_cm[2] as f32 / 100.0;
    let x1 = part.max_cm[0] as f32 / 100.0;
    let y1 = part.max_cm[1] as f32 / 100.0;
    let z1 = part.max_cm[2] as f32 / 100.0;

    let n = part.subdivisions.max(1) as usize;

    // Each face is defined by origin corner, U-axis edge, V-axis edge, outward normal, tangent.
    struct FaceDef {
        origin: [f32; 3],
        du: [f32; 3],
        dv: [f32; 3],
        normal: [f32; 3],
        tangent: [f32; 4],
    }

    let faces = [
        // +Z front
        FaceDef {
            origin: [x0, y0, z1],
            du: [x1 - x0, 0.0, 0.0],
            dv: [0.0, y1 - y0, 0.0],
            normal: [0.0, 0.0, 1.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
        // -Z back
        FaceDef {
            origin: [x1, y0, z0],
            du: [x0 - x1, 0.0, 0.0],
            dv: [0.0, y1 - y0, 0.0],
            normal: [0.0, 0.0, -1.0],
            tangent: [-1.0, 0.0, 0.0, 1.0],
        },
        // +X right
        FaceDef {
            origin: [x1, y0, z1],
            du: [0.0, 0.0, z0 - z1],
            dv: [0.0, y1 - y0, 0.0],
            normal: [1.0, 0.0, 0.0],
            tangent: [0.0, 0.0, -1.0, 1.0],
        },
        // -X left
        FaceDef {
            origin: [x0, y0, z0],
            du: [0.0, 0.0, z1 - z0],
            dv: [0.0, y1 - y0, 0.0],
            normal: [-1.0, 0.0, 0.0],
            tangent: [0.0, 0.0, 1.0, 1.0],
        },
        // +Y top
        FaceDef {
            origin: [x0, y1, z1],
            du: [x1 - x0, 0.0, 0.0],
            dv: [0.0, 0.0, z0 - z1],
            normal: [0.0, 1.0, 0.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
        // -Y bottom
        FaceDef {
            origin: [x0, y0, z0],
            du: [x1 - x0, 0.0, 0.0],
            dv: [0.0, 0.0, z1 - z0],
            normal: [0.0, -1.0, 0.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
    ];

    let stride = n + 1;
    for face in &faces {
        let base_vertex = *vertex_count;
        for iv in 0..=n {
            let v = iv as f32 / n as f32;
            for iu in 0..=n {
                let u = iu as f32 / n as f32;
                let p = [
                    face.origin[0] + face.du[0] * u + face.dv[0] * v,
                    face.origin[1] + face.du[1] * u + face.dv[1] * v,
                    face.origin[2] + face.du[2] * u + face.dv[2] * v,
                ];
                for axis in 0..3 {
                    if p[axis] < pos_min[axis] {
                        pos_min[axis] = p[axis];
                    }
                    if p[axis] > pos_max[axis] {
                        pos_max[axis] = p[axis];
                    }
                    positions.extend_from_slice(&p[axis].to_le_bytes());
                }
                for &nc in &face.normal {
                    normals.extend_from_slice(&nc.to_le_bytes());
                }
                for &tc in &face.tangent {
                    tangents.extend_from_slice(&tc.to_le_bytes());
                }
                uvs.extend_from_slice(&u.to_le_bytes());
                uvs.extend_from_slice(&(1.0 - v).to_le_bytes());
                *vertex_count += 1;
            }
        }
        for iv in 0..n {
            for iu in 0..n {
                let i0 = (base_vertex + iv * stride + iu) as u16;
                let i1 = (base_vertex + iv * stride + iu + 1) as u16;
                let i2 = (base_vertex + (iv + 1) * stride + iu + 1) as u16;
                let i3 = (base_vertex + (iv + 1) * stride + iu) as u16;
                for idx in [i0, i1, i2, i0, i2, i3] {
                    indices.extend_from_slice(&idx.to_le_bytes());
                }
            }
        }
    }
}

fn push_image(bin: &mut Vec<u8>, slices: &mut Vec<ImageSlice>, png: &[u8]) -> usize {
    let offset = align4(bin);
    bin.extend_from_slice(png);
    let idx = slices.len();
    slices.push(ImageSlice {
        offset,
        length: png.len(),
    });
    idx
}

fn solid_rgba_png(size: u32, rgba: [u8; 4]) -> Vec<u8> {
    let total = (size as usize) * (size as usize);
    let mut pixels = Vec::with_capacity(total * 4);
    for _ in 0..total {
        pixels.extend_from_slice(&rgba);
    }
    encode_rgba_png(size, size, &pixels)
}

fn patterned_srgb_png(size: u32, primary: [u8; 3], accent: [u8; 3]) -> Vec<u8> {
    let mut pixels = Vec::with_capacity((size as usize) * (size as usize) * 4);
    let band = (size / 4).max(1);
    for y in 0..size {
        for x in 0..size {
            let use_accent = ((x / band) + (y / band)).is_multiple_of(2);
            let rgb = if use_accent { accent } else { primary };
            pixels.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
        }
    }
    encode_rgba_png(size, size, &pixels)
}

fn align4(buf: &mut Vec<u8>) -> usize {
    let rem = buf.len() % 4;
    if rem != 0 {
        buf.resize(buf.len() + (4 - rem), 0);
    }
    buf.len()
}
