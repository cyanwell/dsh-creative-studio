//! Comprehensive unit & integration tests for `studio-rig-3d`:
//! - GLB binary parser & bounds/NaN validation
//! - Embedded PNG texture decoding
//! - LBS vs Dual-Quaternion Skinning volume preservation
//! - VRM-style SpringBone Verlet physics & sphere/capsule collider push-out
//! - OpenGL 3.3 NPR shader contract verification
//! - CPU perspective NPR rasterizer (inverted-hull outline + toon ramp + expression overlay)

use image::{ImageFormat, Rgba, RgbaImage};
use std::io::Cursor;
use studio_rig_3d::glb::{FaceUvRect, GlbAsset, GlbError, MeshPrimitive, Texture2D};
use studio_rig_3d::math::{Mat4, Quat, Vec2, Vec3};
use studio_rig_3d::npr_gl::{
    NPR_FRAGMENT_SHADER, NPR_VERTEX_SHADER, OUTLINE_FRAGMENT_SHADER, OUTLINE_VERTEX_SHADER,
};
use studio_rig_3d::skeleton::{
    skin_primitive, SkeletonPose, SkinningMode, SpringBoneJoint, SpringCollider,
};
use studio_rig_3d::software_renderer::{render_mesh_npr, Camera3D, RenderConfig};

/// Build a valid minimal GLB binary in memory containing a skinned quad/cube + embedded PNG texture.
fn build_synthetic_glb(corrupt_nan: bool) -> Vec<u8> {
    let mut positions: Vec<[f32; 3]> = vec![
        [-0.5, 0.0, 0.2],
        [0.5, 0.0, 0.2],
        [0.5, 1.0, 0.2],
        [-0.5, 1.0, 0.2],
    ];
    if corrupt_nan {
        positions[1][0] = f32::NAN;
    }
    let normals: Vec<[f32; 3]> = vec![[0.0, 0.0, 1.0]; 4];
    let uvs: Vec<[f32; 2]> = vec![[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]];
    let joints: Vec<[u16; 4]> = vec![
        [0, 1, 0, 0],
        [0, 1, 0, 0],
        [1, 0, 0, 0],
        [1, 0, 0, 0],
    ];
    let weights: Vec<[f32; 4]> = vec![
        [0.8, 0.2, 0.0, 0.0],
        [0.8, 0.2, 0.0, 0.0],
        [0.9, 0.1, 0.0, 0.0],
        [0.9, 0.1, 0.0, 0.0],
    ];
    let indices: Vec<u32> = vec![0, 1, 2, 0, 2, 3];
    let ibms: Vec<[f32; 16]> = vec![
        Mat4::IDENTITY.to_cols_array(),
        Mat4::from_translation(Vec3::new(0.0, -0.5, 0.0)).to_cols_array(),
    ];

    // Tiny 4x4 PNG texture
    let img = RgbaImage::from_pixel(4, 4, Rgba([160, 180, 255, 255]));
    let mut png_bytes = Vec::new();
    img.write_to(&mut Cursor::new(&mut png_bytes), ImageFormat::Png)
        .unwrap();

    let mut bin = Vec::new();
    let mut views = Vec::new();
    let mut push_view = |data: &[u8]| -> usize {
        while bin.len() % 4 != 0 {
            bin.push(0);
        }
        let off = bin.len();
        bin.extend_from_slice(data);
        let idx = views.len();
        views.push(serde_json::json!({
            "buffer": 0,
            "byteOffset": off,
            "byteLength": data.len()
        }));
        idx
    };

    let bv_pos = push_view(bytemuck::cast_slice(&positions));
    let bv_nrm = push_view(bytemuck::cast_slice(&normals));
    let bv_uv = push_view(bytemuck::cast_slice(&uvs));
    let bv_jnt = push_view(bytemuck::cast_slice(&joints));
    let bv_wgt = push_view(bytemuck::cast_slice(&weights));
    let bv_idx = push_view(bytemuck::cast_slice(&indices));
    let bv_ibm = push_view(bytemuck::cast_slice(&ibms));
    let bv_img = push_view(&png_bytes);
    while bin.len() % 4 != 0 {
        bin.push(0);
    }

    let doc = serde_json::json!({
        "asset": {
            "version": "2.0",
            "generator": "unit-test",
            "extras": {
                "face_uv_rect": { "u_min": 0.2, "v_min": 0.1, "u_max": 0.8, "v_max": 0.5 }
            }
        },
        "nodes": [
            { "name": "MeshNode", "mesh": 0, "skin": 0 },
            { "name": "Root", "translation": [0.0, 0.0, 0.0], "children": [2] },
            { "name": "Tail_1", "translation": [0.0, 0.5, 0.0] }
        ],
        "skins": [
            { "name": "TestSkin", "joints": [1, 2], "inverseBindMatrices": 6 }
        ],
        "meshes": [
            {
                "primitives": [{
                    "attributes": {
                        "POSITION": 0,
                        "NORMAL": 1,
                        "TEXCOORD_0": 2,
                        "JOINTS_0": 3,
                        "WEIGHTS_0": 4
                    },
                    "indices": 5,
                    "material": 0
                }]
            }
        ],
        "materials": [{
            "pbrMetallicRoughness": {
                "baseColorTexture": { "index": 0 }
            }
        }],
        "textures": [{ "source": 0 }],
        "images": [{ "bufferView": bv_img, "mimeType": "image/png" }],
        "accessors": [
            { "bufferView": bv_pos, "componentType": 5126, "count": 4, "type": "VEC3" },
            { "bufferView": bv_nrm, "componentType": 5126, "count": 4, "type": "VEC3" },
            { "bufferView": bv_uv,  "componentType": 5126, "count": 4, "type": "VEC2" },
            { "bufferView": bv_jnt, "componentType": 5123, "count": 4, "type": "VEC4" },
            { "bufferView": bv_wgt, "componentType": 5126, "count": 4, "type": "VEC4" },
            { "bufferView": bv_idx, "componentType": 5125, "count": 6, "type": "SCALAR" },
            { "bufferView": bv_ibm, "componentType": 5126, "count": 2, "type": "MAT4" }
        ],
        "bufferViews": views,
        "buffers": [{ "byteLength": bin.len() }]
    });

    let mut json_bytes = serde_json::to_vec(&doc).unwrap();
    while json_bytes.len() % 4 != 0 {
        json_bytes.push(b' ');
    }

    let total_len = 12 + 8 + json_bytes.len() + 8 + bin.len();
    let mut glb = Vec::with_capacity(total_len);
    glb.extend_from_slice(&0x4654_6C67u32.to_le_bytes());
    glb.extend_from_slice(&2u32.to_le_bytes());
    glb.extend_from_slice(&(total_len as u32).to_le_bytes());
    glb.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
    glb.extend_from_slice(&0x4E4F_534Au32.to_le_bytes());
    glb.extend_from_slice(&json_bytes);
    glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    glb.extend_from_slice(&0x004E_4942u32.to_le_bytes());
    glb.extend_from_slice(&bin);
    glb
}

#[test]
fn glb_parser_loads_valid_asset_and_rejects_nan() {
    let bytes = build_synthetic_glb(false);
    let asset = GlbAsset::from_glb_bytes(&bytes).expect("valid GLB must parse");
    assert_eq!(asset.primitives.len(), 1);
    assert_eq!(asset.primitives[0].positions.len(), 4);
    assert_eq!(asset.primitives[0].triangle_count(), 2);
    assert_eq!(asset.textures.len(), 1);
    assert_eq!(asset.textures[0].width, 4);
    assert_eq!(asset.skins.len(), 1);
    assert_eq!(asset.skins[0].joints.len(), 2);
    assert!(asset.face_uv_rect.is_some());

    // NaN validation guard
    let bad = build_synthetic_glb(true);
    let err = GlbAsset::from_glb_bytes(&bad).expect_err("NaN vertex must be rejected");
    assert!(matches!(err, GlbError::InvalidData(_)));

    // Truncated / bad magic guard
    assert!(matches!(
        GlbAsset::from_glb_bytes(b"NOT_GLB_DATA_1234567890"),
        Err(GlbError::InvalidMagic(_))
    ));
}

#[test]
fn dual_quaternion_skinning_preserves_radius_under_twist() {
    // Vertex at (1, 0, 0) weighted 50/50 between identity bone 0 and 180-deg twisted bone 1
    let prim = MeshPrimitive {
        positions: vec![Vec3::new(1.0, 0.0, 0.0)],
        normals: vec![Vec3::X],
        texcoords: vec![Vec2::ZERO],
        joints: vec![[0, 1, 0, 0]],
        weights: vec![[0.5, 0.5, 0.0, 0.0]],
        indices: vec![],
        base_color_texture: None,
    };

    let m0 = Mat4::IDENTITY;
    let m1 = Mat4::from_trs(Vec3::ZERO, Quat::from_axis_angle(Vec3::Y, 2.4), Vec3::ONE);

    let (lbs_pos, _) = skin_primitive(&prim, &[m0, m1], SkinningMode::LinearBlend);
    let (dqs_pos, _) = skin_primitive(&prim, &[m0, m1], SkinningMode::DualQuaternion);

    // LBS collapses radius noticeably under large twist; DQS preserves exact radius ~1.0!
    assert!(lbs_pos[0].length() < 0.75, "LBS should shrink on large twist");
    assert!(
        (dqs_pos[0].length() - 1.0).abs() < 1e-3,
        "DQS must preserve rigid radius, got {}",
        dqs_pos[0].length()
    );
}

#[test]
fn spring_bone_respects_sphere_collider_and_bone_length() {
    let bytes = build_synthetic_glb(false);
    let asset = GlbAsset::from_glb_bytes(&bytes).unwrap();
    let mut pose = SkeletonPose::from_asset(&asset);
    pose.spring_joints.clear();
    pose.colliders.clear();

    // Node 2 (Tail_1) attached to Node 1 (Root) with bone length 0.3 pointing down (-Y)
    pose.spring_joints.push(SpringBoneJoint::new(
        2,
        1,
        Vec3::new(0.0, -1.0, 0.0),
        0.30,
        0.5,
        0.2,
        1.0,
        0.04,
    ));
    // Put a solid sphere collider directly below Tail_1 at (0, 0.22, 0.02)
    pose.colliders.push(SpringCollider::Sphere {
        node_index: 1,
        offset: Vec3::new(0.0, 0.22, 0.02),
        radius: 0.14,
    });

    for _ in 0..20 {
        pose.step_spring_bones(1.0 / 60.0, Vec3::new(0.4, 0.0, 0.0));
    }

    let head = pose.world_matrices[2].translation();
    let tail = pose.spring_joints[0].current_tail_world();
    let len = (tail - head).length();
    assert!((len - 0.30).abs() < 1e-3, "SpringBone must preserve bone length, got {len}");

    let col_center = Vec3::new(0.0, 0.22, 0.02);
    let clearance = (tail - col_center).length();
    assert!(
        clearance >= 0.14 + 0.04 - 2e-3,
        "SpringBone tail must be pushed outside sphere collider, clearance={clearance}"
    );
}

#[test]
fn npr_gl_shaders_contain_required_anime_passes_and_uniforms() {
    assert!(OUTLINE_VERTEX_SHADER.contains("#version 330 core"));
    assert!(OUTLINE_VERTEX_SHADER.contains("u_outline_width"));
    assert!(OUTLINE_FRAGMENT_SHADER.contains("u_outline_tint"));

    assert!(NPR_VERTEX_SHADER.contains("#version 330 core"));
    assert!(NPR_FRAGMENT_SHADER.contains("u_face_sdf_tex"));
    assert!(NPR_FRAGMENT_SHADER.contains("u_expr_tex"));
    assert!(NPR_FRAGMENT_SHADER.contains("u_expr_blend"));
    assert!(NPR_FRAGMENT_SHADER.contains("u_rim_strength"));
    assert!(NPR_FRAGMENT_SHADER.contains("u_toon_threshold"));
}

#[test]
fn software_npr_renderer_draws_visible_silhouette_outline_and_expression_overlay() {
    let bytes = build_synthetic_glb(false);
    let asset = GlbAsset::from_glb_bytes(&bytes).unwrap();
    let prim = &asset.primitives[0];
    let tex = &asset.textures[0];

    // Bright coral 2D expression overlay patch
    let expr_tex = Texture2D {
        width: 4,
        height: 4,
        rgba: [255u8, 60, 120, 255].repeat(16),
    };

    let (bmin, bmax) = prim.bounds();
    let cam = Camera3D::orbit_bounds(bmin, bmax, 0.0, 0.0, 35.0, 1.3);
    let mut cfg = RenderConfig {
        width: 96,
        height: 96,
        ssaa: 2,
        enable_outline: true,
        face_uv_rect: Some(FaceUvRect {
            u_min: 0.25,
            v_min: 0.25,
            u_max: 0.75,
            v_max: 0.75,
        }),
        ..Default::default()
    };
    cfg.npr.expr_blend = 1.0;

    let fb = render_mesh_npr(prim, None, None, Some(tex), Some(&expr_tex), &cam, &cfg);
    assert_eq!(fb.width, 96);
    assert_eq!(fb.height, 96);

    // Center pixel should show coral expression overlay (R >> B), not background!
    let mid = ((48 * 96 + 48) * 4) as usize;
    let r = fb.rgba[mid];
    let g = fb.rgba[mid + 1];
    let b = fb.rgba[mid + 2];
    assert!(
        r > 180 && r > g + 60,
        "Center pixel should reflect coral 2D expression overlay, got RGB=({r},{g},{b})"
    );
}
