#![forbid(unsafe_code)]
//! Offline GLB admission and material-swatch witness for the dock signal housing (#1).
//!
//! Run with:
//!   cargo run --frozen --example asset_gate
//!   cargo test --frozen --example asset_gate

use shoreline::SignalView;
use shoreline::glb::swatch::{
    SwatchVariant, build_signal_swatch_glb, evaluate_normative_response, srgb_byte_to_linear,
};
use shoreline::glb::{AdmissionLimits, admit_glb};
use std::time::Instant;

fn main() {
    let limits = AdmissionLimits::default();
    println!(
        "{:<22} {:>6} {:>7} {:>5} {:>4} {:>7} {:<8} {:<16} sha256[..12]",
        "variant", "glb_B", "dec_B", "verts", "tris", "us", "alpha", "bounds_match"
    );
    for variant in SwatchVariant::ALL {
        let glb = build_signal_swatch_glb(variant);
        let t0 = Instant::now();
        let report = admit_glb(&glb, &limits).expect("synthetic swatch must pass admission");
        let elapsed_us = t0.elapsed().as_micros();
        let bounds_ok = report.bounds_cm == SignalView::COLLISION;
        let mat = &report.materials[0];
        println!(
            "{:<22} {:>6} {:>7} {:>5} {:>4} {:>7} {:<8} {:<16} {}",
            variant.name(),
            report.glb_bytes,
            report.decoded_texture_bytes,
            report.vertex_count,
            report.triangle_count,
            elapsed_us,
            mat.alpha_mode.as_str(),
            if bounds_ok { "exact" } else { "mismatch" },
            &report.sha256[..12],
        );
    }

    // Normative vs misinterpretation control comparison (Dec 27 witness).
    let norm = evaluate_normative_response(
        188,
        [250, 204, 51],
        [128, 255, 255],
        [128, 191, 238],
        230,
        &[255, 255, 0, 0],
        0.5,
    );
    let wrong_linear_base = 188.0f32 / 255.0;
    let wrong_srgb_roughness = srgb_byte_to_linear(204);
    let inverted_normal = evaluate_normative_response(
        188,
        [250, 204, 51],
        [128, 255, 255],
        [128, 64, 238], // -Y inverted green channel
        230,
        &[255, 255, 0, 0],
        0.5,
    );
    println!(
        "\nchannel witness: base_lin={:.4} (wrong_no_srgb={:.4}) rough_G={:.4} (wrong_srgb={:.4}) metal_B={:.4} occ_R={:.4} n_dot_l(+Y)={:.4} vs (-Y)={:.4} mask_pass={:.2}",
        norm.linear_base_r,
        wrong_linear_base,
        norm.roughness,
        wrong_srgb_roughness,
        norm.metalness,
        norm.occlusion,
        norm.normal_dot_light,
        inverted_normal.normal_dot_light,
        norm.alpha_pass_fraction,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use shoreline::glb::{AlphaMode, ColorSpace};
    use shoreline::{Action, Edit, Shoreline, Visitor};

    #[test]
    fn all_six_swatches_pass_admission_and_preserve_signal_collision_and_semantics() {
        let limits = AdmissionLimits::default();
        let mut world = Shoreline::default();
        let placement = world
            .commit(
                Visitor::Builder,
                Edit {
                    id: 1,
                    expected: 0,
                    action: Action::Place,
                },
            )
            .unwrap();
        let baseline = world.signal(Visitor::Operator).unwrap();
        assert_eq!(baseline.placement, placement);

        let mut digests = Vec::new();
        for variant in SwatchVariant::ALL {
            let bytes = build_signal_swatch_glb(variant);
            let admitted = admit_glb(&bytes, &limits).unwrap();
            let again = admit_glb(&bytes, &limits).unwrap();
            assert_eq!(admitted, again, "admission must be deterministic");
            assert_eq!(admitted.bounds_cm, SignalView::COLLISION);
            assert_eq!(admitted.vertex_count, 24);
            assert_eq!(admitted.triangle_count, 12);
            assert_eq!(admitted.decoded_texture_bytes, 4 * 4 * 4);
            assert_eq!(admitted.materials.len(), 1);
            let mat = &admitted.materials[0];
            match variant {
                SwatchVariant::BaseColorOnly => {
                    assert_eq!(
                        mat.base_color_texture.unwrap().color_space,
                        ColorSpace::Srgb
                    );
                    assert_eq!(mat.alpha_mode, AlphaMode::Opaque);
                }
                SwatchVariant::MetallicRoughness => {
                    assert_eq!(
                        mat.metallic_roughness_texture.unwrap().color_space,
                        ColorSpace::Linear
                    );
                }
                SwatchVariant::NormalMap => {
                    assert_eq!(mat.normal_texture.unwrap().color_space, ColorSpace::Linear);
                }
                SwatchVariant::Occlusion => {
                    assert_eq!(
                        mat.occlusion_texture.unwrap().color_space,
                        ColorSpace::Linear
                    );
                }
                SwatchVariant::Emissive => {
                    assert_eq!(mat.emissive_texture.unwrap().color_space, ColorSpace::Srgb);
                }
                SwatchVariant::AlphaMask => {
                    assert_eq!(mat.alpha_mode, AlphaMode::Mask);
                    assert!((mat.alpha_cutoff - 0.5).abs() < 1e-6);
                    assert!(mat.double_sided);
                }
            }
            digests.push(admitted.sha256);
        }
        // Every variant produces a distinct content hash while world state stays identical.
        digests.sort();
        digests.dedup();
        assert_eq!(digests.len(), SwatchVariant::ALL.len());
        assert_eq!(world.signal(Visitor::Operator).unwrap(), baseline);
    }

    #[test]
    fn channel_controls_detect_gamma_channel_swap_and_inverted_normal_errors() {
        let ok = evaluate_normative_response(
            188,
            [250, 204, 51],
            [128, 255, 255],
            [128, 191, 238],
            230,
            &[255, 255, 0, 0],
            0.5,
        );
        // sRGB 188 decodes to ~0.503 linear vs 0.737 if erroneously kept linear.
        assert!((ok.linear_base_r - 0.503).abs() < 0.01);
        assert!((188.0f32 / 255.0 - ok.linear_base_r) > 0.20);

        // Roughness = G (~0.80) vs Metalness = B (~0.20); R distractor (~0.98) ignored.
        assert!((ok.roughness - 0.80).abs() < 0.01);
        assert!((ok.metalness - 0.20).abs() < 0.01);
        // Incorrectly sRGB-decoding linear roughness distorts 0.80 -> ~0.604.
        assert!((ok.roughness - srgb_byte_to_linear(204)) > 0.15);

        // Occlusion = R (~0.502), not G/B distractors (1.0).
        assert!((ok.occlusion - 0.502).abs() < 0.01);

        // Inverted -Y normal drops dot product against +Y/+Z light sharply (>0.45 delta).
        let inverted = evaluate_normative_response(
            188,
            [250, 204, 51],
            [128, 255, 255],
            [128, 64, 238],
            230,
            &[255, 255, 0, 0],
            0.5,
        );
        assert!(ok.normal_dot_light > 0.99);
        assert!(ok.normal_dot_light - inverted.normal_dot_light > 0.45);
        assert!((ok.alpha_pass_fraction - 0.5).abs() < 1e-6);
    }
}
