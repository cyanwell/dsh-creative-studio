//! SoulRig v4 80-layer commercial PSD live rigging, diagnostics, 9-pose visual QA & 18fps reel verifier.
//!
//! Usage:
//!   cargo run --release -p studio-rig --example soulrig_v4_80layer_verify -- <input_psd> <output_dir> [--skip-gif]

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::time::Instant;

use image::RgbaImage;
use studio_rig::autorig::{AutoRigOptions, auto_rig_from_layers};
use studio_rig::container::write_soulrig_file;
use studio_rig::eval::{EvaluatedFrame, RigRuntime};
use studio_rig::ir::*;
use studio_rig::mesh::{MeshGenOptions, generate_mesh_for_layer_with_semantic};
use studio_rig::motion::find_builtin_motion;
use studio_rig::physics::PhysicsSolver;
use studio_rig::psd::read_psd;
use studio_rig::raster::{CpuRasterizer, render_motion_reel_gif};
use studio_rig::semantic::classify_layers;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        eprintln!(
            "Usage: {} <input_psd_path> <output_dir> [--skip-gif]",
            args.first()
                .map(String::as_str)
                .unwrap_or("soulrig_v4_80layer_verify")
        );
        std::process::exit(2);
    }
    let psd_path = PathBuf::from(&args[1]);
    let out_dir = PathBuf::from(&args[2]);
    let skip_gif = args.iter().any(|a| a == "--skip-gif");

    fs::create_dir_all(&out_dir)?;

    let t0 = Instant::now();
    println!("[1/5] Reading PSD: {}", psd_path.display());
    let psd_bytes = fs::read(&psd_path)?;
    let psd_doc = read_psd(&psd_bytes)?;
    println!(
        "      Parsed PSD: {}x{}, {} layers ({:.2} MB) in {:.2}s",
        psd_doc.width,
        psd_doc.height,
        psd_doc.layers.len(),
        psd_bytes.len() as f64 / 1024.0 / 1024.0,
        t0.elapsed().as_secs_f64()
    );

    println!("\n[2/5] Auditing 80-layer semantic recognition, blend modes, clipping & Delaunay meshes ...");
    let sem_matches = classify_layers(&psd_doc.layers, psd_doc.width, &[]);
    let base_mesh_opt = MeshGenOptions::default();

    let mut unknown_count = 0usize;
    let mut fallback_count = 0usize;
    let mut total_verts = 0usize;
    let mut total_tris = 0usize;
    let mut hand_slot_hits: Vec<(BodySide, u8, String)> = Vec::new();
    let mut eyelid_skin_hits = 0usize;
    let mut mouth_skin_hits = 0usize;
    let mut last_base_name: Option<String> = None;

    println!(
        "{:>3} | {:26} | {:30} | {:8} | {:4} | {:20} | {:4} | {:5} | {:5} | {:4}",
        "Idx", "Layer Name", "SemanticPart", "Blend", "Clip", "ClipBase", "Vis", "Verts", "Tris", "FB"
    );
    println!("{}", "-".repeat(134));

    for (idx, layer) in psd_doc.layers.iter().enumerate() {
        let sm = &sem_matches[idx];
        let clip_base = if layer.clipping {
            last_base_name.clone().unwrap_or_else(|| "<none>".into())
        } else {
            last_base_name = Some(layer.name.clone());
            "-".into()
        };

        let mut opt = base_mesh_opt.clone();
        if sm.part.is_eye_white()
            || sm.part.is_eye_lash()
            || sm.part.is_eyelid_skin()
            || sm.part.is_eyelid_crease()
            || sm.part.is_eye_iris()
            || sm.part.is_eye_pupil()
            || sm.part.is_eye_highlight()
            || sm.part.is_eyebrow()
            || sm.part.is_mouth_skin()
            || sm.part.is_teeth()
            || matches!(
                sm.part,
                SemanticPart::MouthInterior | SemanticPart::MouthLip | SemanticPart::Tongue
            )
        {
            opt.grid_step = opt.grid_step.min(10.0);
            opt.simplify_epsilon = opt.simplify_epsilon.min(1.2);
        }

        let gm = generate_mesh_for_layer_with_semantic(layer, &opt, sm.part);
        let verts = gm.positions.len();
        let tris = gm.indices.len() / 3;
        total_verts += verts;
        total_tris += tris;
        if sm.part == SemanticPart::Unknown {
            unknown_count += 1;
        }
        if gm.used_fallback {
            fallback_count += 1;
        }
        if let SemanticPart::HandGestureSlot { side, slot_index } = sm.part {
            hand_slot_hits.push((side, slot_index, layer.name.clone()));
        }
        if sm.part.is_eyelid_skin() {
            eyelid_skin_hits += 1;
        }
        if sm.part.is_mouth_skin() {
            mouth_skin_hits += 1;
        }

        println!(
            "{:>3} | {:26} | {:30} | {:8} | {:4} | {:20} | {:4} | {:5} | {:5} | {:4}",
            idx + 1,
            truncate_str(&layer.name, 26),
            truncate_str(&format!("{:?}", sm.part), 30),
            format!("{:?}", layer.blend_mode),
            if layer.clipping { "YES" } else { "no" },
            truncate_str(&clip_base, 20),
            if layer.visible { "on" } else { "off" },
            verts,
            tris,
            if gm.used_fallback { "YES!" } else { "ok" },
        );
    }

    println!("{}", "-".repeat(134));
    println!(
        "SUMMARY: layers={}, unknown={}, fallback_rect={}, total_verts={}, total_tris={}, hand_slots={}, eyelid_skin={}, mouth_skin={}",
        psd_doc.layers.len(),
        unknown_count,
        fallback_count,
        total_verts,
        total_tris,
        hand_slot_hits.len(),
        eyelid_skin_hits,
        mouth_skin_hits
    );

    if unknown_count > 0 {
        return Err(format!("AUDIT FAILED: {unknown_count} layers fell back to SemanticPart::Unknown").into());
    }
    if fallback_count > 0 {
        return Err(format!("AUDIT FAILED: {fallback_count} layers fell back to coarse rect grid").into());
    }

    let t1 = Instant::now();
    println!("\n[3/5] Running SoulRig v4 AutoRig & exporting .soulrig container ...");
    let opts = AutoRigOptions {
        project_name: "SoulRig v4 80-Layer Master".into(),
        ..Default::default()
    };
    let doc = auto_rig_from_layers(&psd_doc.layers, psd_doc.width, psd_doc.height, &opts, None)?;
    doc.validate().map_err(|e| format!("SoulRigDocument::validate failed: {e}"))?;

    // Verify all 12 hand gesture slots are attached to wrist deformers & visible for opacity_grid crossfade
    for m in &doc.meshes {
        if let SemanticPart::HandGestureSlot { side, slot_index } = m.semantic {
            let expected_parent = match side {
                BodySide::Left => "deformer_arm_l_wrist",
                BodySide::Right => "deformer_arm_r_wrist",
                BodySide::Center => "def_body_breath",
            };
            if m.parent_deformer_id.as_deref() != Some(expected_parent) {
                return Err(format!(
                    "Hand slot {} ({:?} #{}) mounted to {:?}, expected {}",
                    m.name, side, slot_index, m.parent_deformer_id, expected_parent
                )
                .into());
            }
            if !m.visible || m.opacity_grid.is_none() {
                return Err(format!(
                    "Hand slot {} must be visible=true with opacity_grid (visible={}, has_grid={})",
                    m.name,
                    m.visible,
                    m.opacity_grid.is_some()
                )
                .into());
            }
        }
    }

    println!(
        "      AutoRig v4 OK: {} meshes, {} deformers, {} physics groups, {} IK chains in {:.2}s",
        doc.meshes.len(),
        doc.deformers.len(),
        doc.physics_groups.len(),
        doc.ik_chains.len(),
        t1.elapsed().as_secs_f64()
    );
    for ik in &doc.ik_chains {
        println!(
            "      IK {:10} (left={}): shoulder=[{:.1}, {:.1}], elbow=[{:.1}, {:.1}], wrist=[{:.1}, {:.1}], reach={:.1}",
            ik.id,
            ik.is_char_left,
            ik.rest_shoulder[0],
            ik.rest_shoulder[1],
            ik.rest_elbow[0],
            ik.rest_elbow[1],
            ik.rest_wrist[0],
            ik.rest_wrist[1],
            ik.workspace_radius
        );
    }

    let soulrig_path = out_dir.join("yanqing-v4-80layers.soulrig");
    write_soulrig_file(&doc, &soulrig_path)?;
    let soulrig_size = fs::metadata(&soulrig_path)?.len();
    println!(
        "      Exported container: {} ({:.2} MB)",
        soulrig_path.display(),
        soulrig_size as f64 / 1024.0 / 1024.0
    );

    println!("\n[4/5] Rendering 9 high-res (768x1024) live verification poses & 3x3 contact sheet ...");
    let raster = CpuRasterizer::from_document(&doc)?;
    let bg = Some([246u8, 248, 253, 255]);
    let tile_w = 768u32;
    let tile_h = 1024u32;

    let pose_specs = build_nine_verification_poses(&doc);
    let mut rendered_tiles: Vec<(String, RgbaImage)> = Vec::with_capacity(9);

    for (idx, (slug, label, params)) in pose_specs.into_iter().enumerate() {
        let evaluated = RigRuntime::evaluate_with_params(&doc, &params, Vec::new());
        audit_pose_bounds(idx + 1, &slug, &doc, &evaluated);

        let rgba = raster.render_rgba(&doc, &evaluated, tile_w, tile_h, bg)?;
        let img = RgbaImage::from_raw(tile_w, tile_h, rgba)
            .ok_or("failed to build pose RgbaImage")?;
        let single_path = out_dir.join(format!("pose_{:02}_{slug}.png", idx + 1));
        img.save(&single_path)?;
        println!("      Pose {:02} [{}]: saved {}", idx + 1, label, single_path.display());
        rendered_tiles.push((label, img));
    }

    let grid_img = compose_3x3_contact_sheet(&rendered_tiles, tile_w, tile_h);
    let grid_path = out_dir.join("soulrig_v4_80layers_live_9poses.png");
    grid_img.save(&grid_path)?;
    println!(
        "      Saved 3x3 contact sheet: {} ({}x{})",
        grid_path.display(),
        grid_img.width(),
        grid_img.height()
    );

    if !skip_gif {
        println!("\n[5/5] Exporting 18fps free-motion showcase GIF ...");
        let t_gif = Instant::now();
        let reel_ids = [
            "wave_hello",
            "heart_hands",
            "point_explain",
            "think_chin",
            "happy_cheer",
            "butterfly_twirl",
        ];
        let clips: Vec<_> = reel_ids
            .iter()
            .filter_map(|id| find_builtin_motion(id))
            .collect();
        let gif_bytes = render_motion_reel_gif(&doc, &clips, 360, 480, 18)?;
        let gif_path = out_dir.join("yanqing_v4_80layers_reel.gif");
        fs::write(&gif_path, &gif_bytes)?;
        println!(
            "      Exported 18fps GIF: {} ({:.2} MB) in {:.2}s",
            gif_path.display(),
            gif_bytes.len() as f64 / 1024.0 / 1024.0,
            t_gif.elapsed().as_secs_f64()
        );
    } else {
        println!("\n[5/5] Skipping GIF export (--skip-gif)");
    }

    println!("\nALL VERIFICATION STEPS COMPLETED in {:.2}s", t0.elapsed().as_secs_f64());
    Ok(())
}

fn sample_clip_at(doc: &SoulRigDocument, clip_id: &str, t_sec: f32) -> HashMap<String, f32> {
    let mut params = doc.default_param_map();
    if let Some(clip) = find_builtin_motion(clip_id) {
        for track in &clip.tracks {
            if let Some(val) = track.sample(t_sec) {
                let clamped = doc
                    .parameter_def(&track.param_id)
                    .map(|d| d.clamp(val))
                    .unwrap_or(val);
                params.insert(track.param_id.clone(), clamped);
            }
        }
    }
    params
}

fn build_nine_verification_poses(doc: &SoulRigDocument) -> Vec<(String, String, HashMap<String, f32>)> {
    // Pose 1: Neutral smile (Slot0_Relaxed)
    let p1 = doc.default_param_map();

    // Pose 2: Head right +30, up +12, wide open happy mouth
    let mut p2 = doc.default_param_map();
    p2.insert(PARAM_ANGLE_X.into(), 30.0);
    p2.insert(PARAM_ANGLE_Y.into(), 12.0);
    p2.insert(PARAM_ANGLE_Z.into(), 4.0);
    p2.insert(PARAM_EYE_BALL_X.into(), 0.45);
    p2.insert(PARAM_EYE_BALL_Y.into(), 0.20);
    p2.insert(PARAM_MOUTH_OPEN_Y.into(), 0.90);
    p2.insert(PARAM_MOUTH_FORM.into(), 0.60);
    p2.insert(PARAM_BROW_L_Y.into(), 0.25);
    p2.insert(PARAM_BROW_R_Y.into(), 0.25);
    p2.insert(PARAM_HAIR_FRONT.into(), 0.35);
    p2.insert(PARAM_HAIR_SIDE_L.into(), 0.40);
    p2.insert(PARAM_HAIR_SIDE_R.into(), 0.38);
    p2.insert(PARAM_HAIR_BACK_L.into(), 0.32);
    p2.insert(PARAM_HAIR_BACK_C.into(), 0.28);
    p2.insert(PARAM_HAIR_BACK_R.into(), 0.30);

    // Pose 3: Head left -25, crescent wink + blush
    let mut p3 = doc.default_param_map();
    p3.insert(PARAM_ANGLE_X.into(), -25.0);
    p3.insert(PARAM_ANGLE_Z.into(), 10.0);
    p3.insert(PARAM_EYE_L_OPEN.into(), 0.0);
    p3.insert(PARAM_EYE_L_SMILE.into(), 1.0);
    p3.insert(PARAM_EYE_R_SMILE.into(), 0.40);
    p3.insert(PARAM_EYE_BALL_X.into(), -0.35);
    p3.insert(PARAM_CHEEK_BLUSH.into(), 0.90);
    p3.insert(PARAM_MOUTH_FORM.into(), 0.85);
    p3.insert(PARAM_MOUTH_OPEN_Y.into(), 0.22);
    p3.insert(PARAM_BROW_L_Y.into(), 0.30);
    p3.insert(PARAM_BROW_R_Y.into(), 0.35);

    // Pose 4: Soft-IK high wave hello (wave_hello + Soft-IK target at outer ear height + Slot1_Wave)
    let mut p4 = sample_clip_at(doc, "wave_hello", 1.18);
    p4.insert(PARAM_ARM_L_IK_WEIGHT.into(), 1.0);
    p4.insert(PARAM_ARM_L_IK_X.into(), 0.56);
    p4.insert(PARAM_ARM_L_IK_Y.into(), 0.62);
    p4.insert(PARAM_ARM_L_WRIST.into(), 10.0);
    p4.insert(PARAM_HAND_L_GESTURE.into(), 1.0);
    p4.insert(PARAM_SLEEVE_CUFF_L.into(), -0.35);

    // Pose 5: Two-hand heart (heart_hands + Slot2_Heart)
    let mut p5 = sample_clip_at(doc, "heart_hands", 1.50);
    p5.insert(PARAM_HAND_L_GESTURE.into(), 2.0);
    p5.insert(PARAM_HAND_R_GESTURE.into(), 2.0);

    // Pose 6: Single-hand point explain (point_explain + Slot4_Point)
    let mut p6 = sample_clip_at(doc, "point_explain", 1.25);
    p6.insert(PARAM_HAND_R_GESTURE.into(), 4.0);

    // Pose 7: Chin rest thinking (think_chin + Soft-IK targeting chin cheek + Slot5_ChinRest)
    let mut p7 = sample_clip_at(doc, "think_chin", 1.40);
    p7.insert(PARAM_ARM_R_IK_WEIGHT.into(), 1.0);
    p7.insert(PARAM_ARM_R_IK_X.into(), 0.16);
    p7.insert(PARAM_ARM_R_IK_Y.into(), 0.44);
    p7.insert(PARAM_ARM_R_WRIST.into(), -18.0);
    p7.insert(PARAM_HAND_R_GESTURE.into(), 5.0);

    // Pose 8: Cheerful fist cheer (happy_cheer + Slot3_Fist)
    let mut p8 = sample_clip_at(doc, "happy_cheer", 1.45);
    p8.insert(PARAM_HAND_L_GESTURE.into(), 3.0);
    p8.insert(PARAM_HAND_R_GESTURE.into(), 3.0);

    // Pose 9: Live PhysicsSolver hair whip + body lean + silver chain + skirt sway
    let mut p9 = doc.default_param_map();
    let mut phys = PhysicsSolver::from_document(doc);
    phys.stabilize(doc, &mut p9);
    let dt = 1.0 / 60.0;
    // Swing head & body left first, then snap right to excite full multi-segment pendulum lag
    for step in 0..56 {
        let t = step as f32 * dt;
        let (ax, az, bx, bz) = if t < 0.42 {
            let u = (t / 0.42).clamp(0.0, 1.0);
            let s = u * u * (3.0 - 2.0 * u);
            (-34.0 * s, -12.0 * s, -10.0 * s, -8.0 * s)
        } else {
            let u = ((t - 0.42) / 0.44).clamp(0.0, 1.0);
            let s = u * u * (3.0 - 2.0 * u);
            (
                -34.0 + 68.0 * s,
                -12.0 + 25.0 * s,
                -10.0 + 22.0 * s,
                -8.0 + 18.0 * s,
            )
        };
        p9.insert(PARAM_ANGLE_X.into(), ax);
        p9.insert(PARAM_ANGLE_Z.into(), az);
        p9.insert(PARAM_ANGLE_Y.into(), 6.0);
        p9.insert(PARAM_BODY_ANGLE_X.into(), bx);
        p9.insert(PARAM_BODY_ANGLE_Z.into(), bz);
        p9.insert(PARAM_BODY_POS_X.into(), bx / 45.0);
        p9.insert(PARAM_MOUTH_FORM.into(), 0.75);
        p9.insert(PARAM_MOUTH_OPEN_Y.into(), 0.25);
        p9.insert(PARAM_EYE_L_SMILE.into(), 0.40);
        p9.insert(PARAM_EYE_R_SMILE.into(), 0.40);
        phys.step(doc, &mut p9, dt);
    }

    vec![
        ("neutral".into(), "P1 NEUTRAL RELAXED".into(), p1),
        ("turn_open_mouth".into(), "P2 TURN+30 OPEN MOUTH".into(), p2),
        ("wink_blush".into(), "P3 WINK CRESCENT BLUSH".into(), p3),
        ("softik_wave".into(), "P4 SOFT-IK WAVE SLOT1".into(), p4),
        ("heart_hands".into(), "P5 HEART HANDS SLOT2".into(), p5),
        ("point_explain".into(), "P6 POINT EXPLAIN SLOT4".into(), p6),
        ("think_chin".into(), "P7 THINK CHIN SLOT5".into(), p7),
        ("happy_cheer".into(), "P8 CHEER FISTS SLOT3".into(), p8),
        ("physics_sway".into(), "P9 PHYSICS HAIR+SKIRT".into(), p9),
    ]
}

fn audit_pose_bounds(
    pose_num: usize,
    slug: &str,
    doc: &SoulRigDocument,
    evaluated: &EvaluatedFrame,
) {
    let cw = doc.canvas.width as f32;
    let ch = doc.canvas.height as f32;
    for m in &evaluated.meshes {
        if !m.visible || m.opacity < 0.25 {
            continue;
        }
        if m.name.starts_with("Hand_") {
            let mut min_x = f32::INFINITY;
            let mut max_x = f32::NEG_INFINITY;
            let mut min_y = f32::INFINITY;
            let mut max_y = f32::NEG_INFINITY;
            for p in &m.positions {
                min_x = min_x.min(p[0]);
                max_x = max_x.max(p[0]);
                min_y = min_y.min(p[1]);
                max_y = max_y.max(p[1]);
            }
            let clipped = min_x < 0.0 || max_x > cw || min_y < 0.0 || max_y > ch;
            println!(
                "      [Audit P{:02} {slug}] active {} (op={:.2}, z={:.0}) bbox=[{:.0}..{:.0}, {:.0}..{:.0}] {}",
                pose_num,
                m.name,
                m.opacity,
                m.draw_order,
                min_x,
                max_x,
                min_y,
                max_y,
                if clipped { "WARNING: CLIPPED!" } else { "IN-BOUNDS" }
            );
        }
    }
}

fn compose_3x3_contact_sheet(
    tiles: &[(String, RgbaImage)],
    tile_w: u32,
    tile_h: u32,
) -> RgbaImage {
    let header_h = 38u32;
    let gap = 10u32;
    let cell_w = tile_w;
    let cell_h = tile_h + header_h;
    let out_w = cell_w * 3 + gap * 4;
    let out_h = cell_h * 3 + gap * 4;
    let mut canvas = RgbaImage::from_pixel(out_w, out_h, image::Rgba([28, 32, 46, 255]));

    for (idx, (label, tile)) in tiles.iter().enumerate().take(9) {
        let col = (idx % 3) as u32;
        let row = (idx / 3) as u32;
        let ox = gap + col * (cell_w + gap);
        let oy = gap + row * (cell_h + gap);

        // Header bar
        for y in oy..(oy + header_h) {
            for x in ox..(ox + cell_w) {
                canvas.put_pixel(x, y, image::Rgba([42, 48, 68, 255]));
            }
        }
        draw_ascii_label(&mut canvas, ox + 14, oy + 10, label, 3, image::Rgba([240, 244, 255, 255]));

        // Tile body
        let ty0 = oy + header_h;
        for y in 0..tile_h.min(tile.height()) {
            for x in 0..tile_w.min(tile.width()) {
                canvas.put_pixel(ox + x, ty0 + y, *tile.get_pixel(x, y));
            }
        }
    }

    canvas
}

fn draw_ascii_label(
    img: &mut RgbaImage,
    x0: u32,
    y0: u32,
    text: &str,
    scale: u32,
    color: image::Rgba<u8>,
) {
    let mut cx = x0;
    for ch in text.chars() {
        let glyph = ascii_glyph_5x7(ch.to_ascii_uppercase());
        for (row, &bits) in glyph.iter().enumerate() {
            for col in 0..5u32 {
                if (bits >> (4 - col)) & 1 != 0 {
                    for sy in 0..scale {
                        for sx in 0..scale {
                            let px = cx + col * scale + sx;
                            let py = y0 + (row as u32) * scale + sy;
                            if px < img.width() && py < img.height() {
                                img.put_pixel(px, py, color);
                            }
                        }
                    }
                }
            }
        }
        cx += 6 * scale;
    }
}

fn ascii_glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
        '3' => [0x1E, 0x01, 0x01, 0x0E, 0x01, 0x01, 0x1E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        '+' => [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        _ => [0x00; 7],
    }
}

fn truncate_str(s: &str, max_len: usize) -> String {
    if s.chars().count() <= max_len {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_len.saturating_sub(1)).collect();
        out.push('~');
        out
    }
}
