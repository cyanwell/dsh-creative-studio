use std::fs;
use std::path::PathBuf;
use std::time::Instant;

use studio_rig::autorig::AutoRigOptions;
use studio_rig::container::write_soulrig_file;
use studio_rig::eval::RigRuntime;
use studio_rig::ir::*;
use studio_rig::motion::find_builtin_motion;
use studio_rig::psd::pack_industrial_layers_dir_to_psd;
use studio_rig::raster::{
    MotionPreset, export_preview_gif, render_frame_png, render_motion_reel_gif,
};
use studio_rig::import_psd_and_auto_rig;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 5 {
        eprintln!(
            "Usage: {} <industrial_layers_dir> <out_psd_path> <out_soulrig_path> <preview_render_dir>",
            args.first().map(String::as_str).unwrap_or("soulrig_v3_industrial_verify")
        );
        std::process::exit(2);
    }
    let manifest_dir = PathBuf::from(&args[1]);
    let out_psd = PathBuf::from(&args[2]);
    let out_rig = PathBuf::from(&args[3]);
    let render_dir = PathBuf::from(&args[4]);

    let t0 = Instant::now();
    println!("[1/4] Packing 31 industrial layers from {} -> PSD ...", manifest_dir.display());
    let (psd_doc, psd_bytes) = pack_industrial_layers_dir_to_psd(&manifest_dir)?;
    if let Some(p) = out_psd.parent() {
        fs::create_dir_all(p)?;
    }
    fs::write(&out_psd, &psd_bytes)?;
    println!(
        "      Wrote standard Adobe PSD: {} ({} layers, {}x{}, {:.2} MB) in {:.2}s",
        out_psd.display(),
        psd_doc.layers.len(),
        psd_doc.width,
        psd_doc.height,
        psd_bytes.len() as f64 / 1024.0 / 1024.0,
        t0.elapsed().as_secs_f64()
    );

    let t1 = Instant::now();
    println!("[2/4] Round-trip reading PSD & running SoulRig v3 AutoRig ...");
    let opts = AutoRigOptions {
        project_name: "砚青 · 工业31层月蝶赛璐璐 v3".into(),
        industrial_dual_mouth: true,
        ..Default::default()
    };
    let doc = import_psd_and_auto_rig(&psd_bytes, &opts, None)?;
    if let Some(p) = out_rig.parent() {
        fs::create_dir_all(p)?;
    }
    write_soulrig_file(&doc, &out_rig)?;
    println!(
        "      AutoRig v3 done: {} meshes, {} deformers, {} physics groups, {} layers -> {} in {:.2}s",
        doc.meshes.len(),
        doc.deformers.len(),
        doc.physics_groups.len(),
        doc.layers.len(),
        out_rig.display(),
        t1.elapsed().as_secs_f64()
    );
    for m in &doc.meshes {
        println!(
            "        mesh {:22} sem={:?} parent={:?} masks={:?} v={} t={}",
            m.name,
            m.semantic,
            m.parent_deformer_id,
            m.mask_meshes,
            m.positions.len(),
            m.indices.len() / 3
        );
    }

    println!("[3/4] Rendering 6 extreme-pose Gate-2 QA stills (768x1024) ...");
    fs::create_dir_all(&render_dir)?;
    let bg = Some([248u8, 249, 253, 255]);

    let poses: Vec<(&str, Vec<(&str, f32)>)> = vec![
        ("yanqing_v3_neutral_20261206.png", vec![]),
        (
            "yanqing_v3_turn35_talk_20261206.png",
            vec![
                (PARAM_ANGLE_X, 35.0),
                (PARAM_ANGLE_Y, 8.0),
                (PARAM_ANGLE_Z, 7.0),
                (PARAM_EYE_BALL_X, 0.55),
                (PARAM_MOUTH_OPEN_Y, 0.85),
                (PARAM_MOUTH_FORM, 0.75),
                (PARAM_HAIR_FRONT, 0.45),
                (PARAM_HAIR_SIDE_L, 0.55),
                (PARAM_HAIR_SIDE_R, 0.45),
                (PARAM_HAIR_BACK_L, 0.40),
                (PARAM_HAIR_BACK_R, 0.35),
                (PARAM_ACCESSORY_SWAY, 0.50),
            ],
        ),
        (
            "yanqing_v3_turn_left35_gaze_20261206.png",
            vec![
                (PARAM_ANGLE_X, -35.0),
                (PARAM_ANGLE_Y, -10.0),
                (PARAM_ANGLE_Z, -8.0),
                (PARAM_EYE_BALL_X, -0.60),
                (PARAM_EYE_BALL_Y, 0.30),
                (PARAM_MOUTH_FORM, 0.65),
                (PARAM_CHEEK_BLUSH, 0.35),
                (PARAM_HAIR_FRONT, -0.45),
                (PARAM_HAIR_SIDE_L, -0.50),
                (PARAM_HAIR_SIDE_R, -0.55),
            ],
        ),
        (
            "yanqing_v3_wink_blush_20261206.png",
            vec![
                (PARAM_ANGLE_X, -14.0),
                (PARAM_ANGLE_Z, 11.0),
                (PARAM_EYE_L_OPEN, 0.0),
                (PARAM_EYE_L_SMILE, 1.0),
                (PARAM_EYE_R_SMILE, 0.35),
                (PARAM_MOUTH_OPEN_Y, 0.55),
                (PARAM_MOUTH_FORM, 0.95),
                (PARAM_CHEEK_BLUSH, 0.85),
                (PARAM_BROW_L_Y, 0.35),
                (PARAM_BROW_R_Y, 0.40),
            ],
        ),
        (
            "yanqing_v3_wave_arm_20261206.png",
            vec![
                (PARAM_ANGLE_X, 14.0),
                (PARAM_ANGLE_Z, -7.0),
                (PARAM_BODY_ANGLE_X, 6.0),
                (PARAM_BODY_ANGLE_Z, 5.0),
                (PARAM_ARM_L_SHOULDER, 48.0),
                (PARAM_ARM_L_ELBOW, -56.0),
                (PARAM_ARM_R_SHOULDER, 12.0),
                (PARAM_ARM_R_ELBOW, -18.0),
                (PARAM_MOUTH_OPEN_Y, 0.72),
                (PARAM_MOUTH_FORM, 0.90),
                (PARAM_SKIRT_SWAY, 0.55),
            ],
        ),
        (
            "yanqing_v3_shy_pucker_20261206.png",
            vec![
                (PARAM_ANGLE_X, 18.0),
                (PARAM_ANGLE_Y, -14.0),
                (PARAM_ANGLE_Z, -13.0),
                (PARAM_EYE_BALL_X, -0.55),
                (PARAM_EYE_BALL_Y, 0.45),
                (PARAM_MOUTH_OPEN_Y, 0.0),
                (PARAM_MOUTH_FORM, 0.30),
                (PARAM_MOUTH_PUCKER, 0.90),
                (PARAM_CHEEK_BLUSH, 1.0),
                (PARAM_BROW_L_ANGLE, -0.45),
                (PARAM_BROW_R_ANGLE, -0.45),
            ],
        ),
    ];

    for (fname, kvs) in poses {
        let mut params = doc.default_param_map();
        for (k, v) in kvs {
            params.insert(k.to_string(), v);
        }
        let evaluated = RigRuntime::evaluate_with_params(&doc, &params, Vec::new());
        let png = render_frame_png(&doc, &evaluated, 768, 1024, bg)?;
        let out_p = render_dir.join(fname);
        fs::write(&out_p, &png)?;
        println!("      Rendered {} ({} KB)", out_p.display(), png.len() / 1024);
    }

    println!("[4/4] Exporting SoulRig v3 3D motion showcase GIF (420x560 @ 12fps) ...");
    let reel_ids = ["wave_hello", "wink_playful", "think_chin", "twirl_spin"];
    let clips: Vec<_> = reel_ids
        .iter()
        .filter_map(|id| find_builtin_motion(id))
        .collect();
    let gif_bytes = if !clips.is_empty() {
        render_motion_reel_gif(&doc, &clips, 420, 560, 12)?
    } else {
        export_preview_gif(&doc, MotionPreset::Showcase, 420, 560, 12, 48)?
    };
    let gif_path = render_dir.join("yanqing_v3_3d_motion_reel_20261206.gif");
    fs::write(&gif_path, &gif_bytes)?;
    println!(
        "      Exported GIF: {} ({:.2} MB) — ALL DONE in {:.2}s",
        gif_path.display(),
        gif_bytes.len() as f64 / 1024.0 / 1024.0,
        t0.elapsed().as_secs_f64()
    );
    Ok(())
}
