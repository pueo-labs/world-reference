use shoreline::glb::image::{crc32, inspect_jpeg, inspect_png};
use shoreline::glb::swatch::{SwatchVariant, build_signal_swatch_glb, pack_glb};
use shoreline::glb::{AdmissionError, AdmissionLimits, admit_glb, sha256_hex};
use shoreline::{Action, Edit, Shoreline, SignalView, Visitor};
use std::{fs, process::Command};

fn minimal_bin_and_geom() -> Vec<u8> {
    // One triangle: 3 VEC3 f32 vertices = 36 bytes
    let verts: [[f32; 3]; 3] = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
    let mut bin = Vec::new();
    for v in verts {
        for c in v {
            bin.extend_from_slice(&c.to_le_bytes());
        }
    }
    bin
}

fn minimal_json(extra: &str, bin_len: usize) -> String {
    format!(
        concat!(
            r#"{{"asset":{{"version":"2.0"}},"#,
            r#""meshes":[{{"primitives":[{{"attributes":{{"POSITION":0}}}}]}}],"#,
            r#""nodes":[{{"mesh":0}}],"#,
            r#""buffers":[{{"byteLength":{bin_len}}}],"#,
            r#""bufferViews":[{{"buffer":0,"byteOffset":0,"byteLength":{bin_len}}}],"#,
            r#""accessors":[{{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3"}}]{extra}}}"#
        ),
        bin_len = bin_len,
        extra = extra,
    )
}

#[test]
fn sha256_matches_nist_vectors() {
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
}

#[test]
fn rejects_malformed_headers_truncation_trailing_bytes_and_external_uris() {
    let limits = AdmissionLimits::default();
    let valid = build_signal_swatch_glb(SwatchVariant::BaseColorOnly);
    assert!(admit_glb(&valid, &limits).is_ok());

    // Truncated bytes
    for len in [0, 4, 12, 19, 24, valid.len() - 4] {
        assert!(admit_glb(&valid[..len], &limits).is_err(), "len={len}");
    }
    // Bad magic and bad version
    let mut bad_magic = valid.clone();
    bad_magic[0] = b'X';
    assert!(matches!(
        admit_glb(&bad_magic, &limits),
        Err(AdmissionError::InvalidHeader(_))
    ));
    let mut bad_ver = valid.clone();
    bad_ver[4] = 1;
    assert!(matches!(
        admit_glb(&bad_ver, &limits),
        Err(AdmissionError::InvalidHeader(_))
    ));
    // Trailing extra bytes after BIN chunk
    let mut trailing = valid.clone();
    trailing.extend_from_slice(&[0, 0, 0, 0]);
    let new_len = trailing.len() as u32;
    trailing[8..12].copy_from_slice(&new_len.to_le_bytes());
    assert!(matches!(
        admit_glb(&trailing, &limits),
        Err(AdmissionError::InvalidChunk(_))
    ));

    // External URI, data URI, and path traversal rejected on buffers and images
    let bin = minimal_bin_and_geom();
    for bad_uri in [
        "https://attacker.invalid/tex.png",
        "../../../etc/passwd",
        "data:application/octet-stream;base64,AAAA",
    ] {
        let j = format!(
            concat!(
                r#"{{"asset":{{"version":"2.0"}},"#,
                r#""meshes":[{{"primitives":[{{"attributes":{{"POSITION":0}}}}]}}],"#,
                r#""buffers":[{{"byteLength":{},"uri":"{}"}}],"#,
                r#""bufferViews":[{{"buffer":0,"byteOffset":0,"byteLength":{}}}],"#,
                r#""accessors":[{{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3"}}]}}"#
            ),
            bin.len(),
            bad_uri,
            bin.len()
        );
        let glb = pack_glb(j.as_bytes(), &bin);
        assert_eq!(
            admit_glb(&glb, &limits),
            Err(AdmissionError::ExternalUriNotAllowed)
        );
    }
}

#[test]
fn rejects_unsupported_extensions_animations_cycles_nan_and_png_bombs() {
    let limits = AdmissionLimits::default();
    let bin = minimal_bin_and_geom();

    // Unsupported extension
    let ext_glb = pack_glb(
        minimal_json(
            r#","extensionsRequired":["KHR_draco_mesh_compression"]"#,
            bin.len(),
        )
        .as_bytes(),
        &bin,
    );
    assert!(matches!(
        admit_glb(&ext_glb, &limits),
        Err(AdmissionError::UnsupportedExtension(ref e)) if e == "KHR_draco_mesh_compression"
    ));

    // Static gate rejects animations and skins
    let anim_glb = pack_glb(
        minimal_json(
            r#","animations":[{"channels":[],"samplers":[]}]"#,
            bin.len(),
        )
        .as_bytes(),
        &bin,
    );
    assert_eq!(
        admit_glb(&anim_glb, &limits),
        Err(AdmissionError::AnimationNotAllowed)
    );

    // Cycle in node hierarchy
    let cycle_json = format!(
        concat!(
            r#"{{"asset":{{"version":"2.0"}},"#,
            r#""meshes":[{{"primitives":[{{"attributes":{{"POSITION":0}}}}]}}],"#,
            r#""nodes":[{{"mesh":0,"children":[1]}},{{"children":[0]}}],"#,
            r#""buffers":[{{"byteLength":{len}}}],"#,
            r#""bufferViews":[{{"buffer":0,"byteOffset":0,"byteLength":{len}}}],"#,
            r#""accessors":[{{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3"}}]}}"#
        ),
        len = bin.len()
    );
    assert!(matches!(
        admit_glb(&pack_glb(cycle_json.as_bytes(), &bin), &limits),
        Err(AdmissionError::InvalidNodeHierarchy(_))
    ));

    // Non-finite vertex coordinate (NaN) in BIN
    let mut nan_bin = bin.clone();
    nan_bin[0..4].copy_from_slice(&f32::NAN.to_le_bytes());
    assert_eq!(
        admit_glb(
            &pack_glb(minimal_json("", nan_bin.len()).as_bytes(), &nan_bin),
            &limits
        ),
        Err(AdmissionError::NonFiniteGeometry)
    );

    // Zero scale transform rejected
    let bad_scale_json = format!(
        concat!(
            r#"{{"asset":{{"version":"2.0"}},"#,
            r#""meshes":[{{"primitives":[{{"attributes":{{"POSITION":0}}}}]}}],"#,
            r#""nodes":[{{"mesh":0,"scale":[1.0,0.0,1.0]}}],"#,
            r#""buffers":[{{"byteLength":{len}}}],"#,
            r#""bufferViews":[{{"buffer":0,"byteOffset":0,"byteLength":{len}}}],"#,
            r#""accessors":[{{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3"}}]}}"#
        ),
        len = bin.len()
    );
    assert_eq!(
        admit_glb(&pack_glb(bad_scale_json.as_bytes(), &bin), &limits),
        Err(AdmissionError::NonFiniteTransform)
    );

    // Tiny PNG claiming 8192x8192 dimensions (decompression bomb) rejected by IHDR check
    let mut bomb_png = vec![137, 80, 78, 71, 13, 10, 26, 10];
    bomb_png.extend_from_slice(&13u32.to_be_bytes());
    let crc_start = bomb_png.len();
    bomb_png.extend_from_slice(b"IHDR");
    bomb_png.extend_from_slice(&8192u32.to_be_bytes());
    bomb_png.extend_from_slice(&8192u32.to_be_bytes());
    bomb_png.extend_from_slice(&[8, 6, 0, 0, 0]);
    let crc = crc32(&bomb_png[crc_start..]);
    bomb_png.extend_from_slice(&crc.to_be_bytes());
    assert_eq!(inspect_png(&bomb_png).unwrap().width, 8192);

    let mut bomb_bin = bin.clone();
    let img_off = bomb_bin.len();
    bomb_bin.extend_from_slice(&bomb_png);
    let bomb_json = format!(
        concat!(
            r#"{{"asset":{{"version":"2.0"}},"#,
            r#""meshes":[{{"primitives":[{{"attributes":{{"POSITION":0}}}}]}}],"#,
            r#""nodes":[{{"mesh":0}}],"#,
            r#""images":[{{"bufferView":1,"mimeType":"image/png"}}],"#,
            r#""buffers":[{{"byteLength":{blen}}}],"#,
            r#""bufferViews":[{{"buffer":0,"byteOffset":0,"byteLength":{glen}}},{{"buffer":0,"byteOffset":{ioff},"byteLength":{ilen}}}],"#,
            r#""accessors":[{{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3"}}]}}"#
        ),
        blen = bomb_bin.len(),
        glen = bin.len(),
        ioff = img_off,
        ilen = bomb_png.len(),
    );
    assert!(matches!(
        admit_glb(&pack_glb(bomb_json.as_bytes(), &bomb_bin), &limits),
        Err(AdmissionError::OversizedTexture { .. })
    ));

    // Invalid sampler code rejected
    let bad_sampler = pack_glb(
        minimal_json(r#","samplers":[{"magFilter":9999}]"#, bin.len()).as_bytes(),
        &bin,
    );
    assert_eq!(
        admit_glb(&bad_sampler, &limits),
        Err(AdmissionError::InvalidSampler)
    );

    // JPEG SOF0 header dimension check
    let jpeg_stub: [u8; 15] = [
        0xFF, 0xD8, // SOI
        0xFF, 0xC0, // SOF0
        0x00, 0x0B, // length 11
        0x08, // 8-bit precision
        0x00, 0x20, // height 32
        0x00, 0x40, // width 64
        0x03, 0x01, 0x11, 0x00,
    ];
    let jpg = inspect_jpeg(&jpeg_stub).unwrap();
    assert_eq!((jpg.width, jpg.height), (64, 32));
}

#[test]
fn cli_validate_glb_and_missing_art_fallback_preserve_world_state() {
    let root = std::env::temp_dir().join(format!("shore-glb-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let glb_path = root.join("signal.glb");
    let bad_path = root.join("bad.glb");
    let ckpt_path = root.join("world.ckpt");

    let valid_glb = build_signal_swatch_glb(SwatchVariant::AlphaMask);
    fs::write(&glb_path, &valid_glb).unwrap();
    fs::write(&bad_path, b"not-a-glb").unwrap();

    // Place signal in world and save checkpoint before any asset import.
    let mut world = Shoreline::default();
    world
        .commit(
            Visitor::Builder,
            Edit {
                id: 1,
                expected: 0,
                action: Action::Place,
            },
        )
        .unwrap();
    let before = world.signal(Visitor::Operator).unwrap();
    world.save(&ckpt_path).unwrap();

    // CLI accepts valid GLB and prints structured JSON receipt.
    let ok = Command::new(env!("CARGO_BIN_EXE_shoreline"))
        .args(["validate-glb", glb_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(ok.status.success(), "{ok:?}");
    let out = String::from_utf8(ok.stdout).unwrap();
    assert!(out.contains(&format!(r#""sha256":"{}""#, sha256_hex(&valid_glb))));
    assert!(out.contains(r#""bounds_cm":{"min":[80,0,270],"max":[120,150,330]}"#));

    // CLI rejects malformed GLB with non-zero exit and leaves world checkpoint untouched.
    let bad = Command::new(env!("CARGO_BIN_EXE_shoreline"))
        .args(["validate-glb", bad_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!bad.status.success());

    // Even with GLB bytes deleted (withheld mesh fallback), restored world keeps exact semantics.
    fs::remove_file(&glb_path).unwrap();
    let restored = Shoreline::restore(&ckpt_path).unwrap();
    let after = restored.signal(Visitor::Operator).unwrap();
    assert_eq!(after, before);
    assert_eq!(after.json(), before.json());
    assert_eq!(
        SignalView::COLLISION,
        admit_glb(&valid_glb, &AdmissionLimits::default())
            .unwrap()
            .bounds_cm
    );

    let _ = fs::remove_file(&bad_path);
    let _ = fs::remove_file(&ckpt_path);
    let _ = fs::remove_dir(&root);
}
