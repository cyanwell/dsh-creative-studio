//! render_3d_turntable — Load a rigged anime `.glb`, animate breathing + SpringBone
//! ears/hair/3-segment tail, and render:
//!   1. `turntable_8angles.png`: 4x2 contact sheet at 0°, 45°, 90°, 135°, 180°, 225°, 270°, 315°
//!   2. `turntable_360.gif`:     36-frame smooth 360° turntable rotation GIF
//!
//! Usage:
//!   cargo run --release --example render_3d_turntable -- <input.glb> <output_dir>

use image::{Rgba, RgbaImage};
use std::env;
use std::fs::{self, File};
use std::path::PathBuf;
use std::time::Instant;
use studio_rig_3d::{
    render_mesh_npr, skin_primitive, Camera3D, GlbAsset, NprMaterialParams, RenderConfig,
    SkeletonPose, SkinningMode,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = env::args().collect();
    if args.len() < 3 {
        eprintln!("Usage: {} <input.glb> <output_dir>", args[0]);
        std::process::exit(1);
    }

    let glb_path = PathBuf::from(&args[1]);
    let out_dir = PathBuf::from(&args[2]);
    fs::create_dir_all(&out_dir)?;

    let t0 = Instant::now();
    println!("[render_3d_turntable] Loading GLB: {}", glb_path.display());
    let asset = GlbAsset::load_file(&glb_path)?;
    let prim = &asset.primitives[0];
    let tex = prim.base_color_texture.and_then(|i| asset.textures.get(i));
    let (bmin, bmax) = prim.bounds();

    println!(
        "[render_3d_turntable] Loaded: {} verts, {} tris, {} nodes, {} skins, {} textures",
        prim.positions.len(),
        prim.triangle_count(),
        asset.nodes.len(),
        asset.skins.len(),
        asset.textures.len()
    );
    println!(
        "[render_3d_turntable] Bounds: min=({:.3}, {:.3}, {:.3}), max=({:.3}, {:.3}, {:.3})",
        bmin.x, bmin.y, bmin.z, bmax.x, bmax.y, bmax.z
    );

    let mut pose = SkeletonPose::from_asset(&asset);
    println!(
        "[render_3d_turntable] Configured {} SpringBone joints & {} body colliders",
        pose.spring_joints.len(),
        pose.colliders.len()
    );

    // -----------------------------------------------------------------------
    // 1. Render 8-Angle Contact Sheet (turntable_8angles.png)
    // -----------------------------------------------------------------------
    let tile_w = 420u32;
    let tile_h = 640u32;
    let angles = [0.0f32, 45.0, 90.0, 135.0, 180.0, 225.0, 270.0, 315.0];
    let mut sheet = RgbaImage::from_pixel(tile_w * 4, tile_h * 2, Rgba([238, 240, 248, 255]));

    // Warm up SpringBone simulation gently so pose looks alive yet clean for inspection
    for step in 0..8 {
        pose.step_procedural_animation(step as f32 * 0.05, 1.0 / 30.0);
    }
    let skin_mats = pose.compute_skin_matrices(&asset, 0);
    let (posed_pos, posed_nrm) = skin_primitive(prim, &skin_mats, SkinningMode::DualQuaternion);

    let mut cfg = RenderConfig {
        width: tile_w,
        height: tile_h,
        ssaa: 2,
        enable_outline: true,
        npr: NprMaterialParams::default(),
        face_uv_rect: asset.face_uv_rect,
        ..Default::default()
    };

    for (idx, &yaw) in angles.iter().enumerate() {
        // Rotate key light gently with camera so every angle is cleanly illuminated
        let yaw_rad = yaw.to_radians();
        let lx = 0.36 * yaw_rad.cos() + 0.72 * yaw_rad.sin();
        let lz = -0.36 * yaw_rad.sin() + 0.72 * yaw_rad.cos();
        cfg.npr.light_dir = [lx, 0.56, lz];

        let cam = Camera3D::orbit_bounds(bmin, bmax, yaw, 4.0, 32.0, 1.18);
        let fb = render_mesh_npr(
            prim,
            Some(&posed_pos),
            Some(&posed_nrm),
            tex,
            None,
            &cam,
            &cfg,
        );
        let tile = fb.to_image();

        let gx = (idx as u32 % 4) * tile_w;
        let gy = (idx as u32 / 4) * tile_h;
        for y in 0..tile_h {
            for x in 0..tile_w {
                sheet.put_pixel(gx + x, gy + y, *tile.get_pixel(x, y));
            }
        }

        // Draw subtle tile divider border & angle badge
        draw_rect_outline(&mut sheet, gx, gy, tile_w, tile_h, Rgba([205, 208, 224, 255]));
        let label = format!("{} DEG", yaw as i32);
        draw_badge(&mut sheet, gx + 14, gy + 14, &label);
    }

    let sheet_path = out_dir.join("turntable_8angles.png");
    sheet.save(&sheet_path)?;
    println!("[render_3d_turntable] Wrote {}", sheet_path.display());

    // -----------------------------------------------------------------------
    // 2. Render 36-Frame 360° Smooth Turntable GIF (turntable_360.gif)
    // -----------------------------------------------------------------------
    let gif_w = 340u16;
    let gif_h = 520u16;
    let gif_path = out_dir.join("turntable_360.gif");
    let mut gif_file = File::create(&gif_path)?;
    let mut encoder = gif::Encoder::new(&mut gif_file, gif_w, gif_h, &[])?;
    encoder.set_repeat(gif::Repeat::Infinite)?;

    let mut gif_cfg = RenderConfig {
        width: gif_w as u32,
        height: gif_h as u32,
        ssaa: 2,
        enable_outline: true,
        npr: NprMaterialParams::default(),
        face_uv_rect: asset.face_uv_rect,
        ..Default::default()
    };

    let n_frames = 36usize;
    let mut anim_pose = SkeletonPose::from_asset(&asset);
    for f in 0..n_frames {
        let t = f as f32 * (1.0 / 15.0);
        anim_pose.step_procedural_animation(t, 1.0 / 15.0);
        let mats = anim_pose.compute_skin_matrices(&asset, 0);
        let (p_pos, p_nrm) = skin_primitive(prim, &mats, SkinningMode::DualQuaternion);

        let yaw = (f as f32) * (360.0 / n_frames as f32);
        let yaw_rad = yaw.to_radians();
        gif_cfg.npr.light_dir = [
            0.36 * yaw_rad.cos() + 0.72 * yaw_rad.sin(),
            0.56,
            -0.36 * yaw_rad.sin() + 0.72 * yaw_rad.cos(),
        ];

        let cam = Camera3D::orbit_bounds(bmin, bmax, yaw, 4.0, 32.0, 1.18);
        let mut fb = render_mesh_npr(
            prim,
            Some(&p_pos),
            Some(&p_nrm),
            tex,
            None,
            &cam,
            &gif_cfg,
        );

        let mut frame = gif::Frame::from_rgba_speed(gif_w, gif_h, &mut fb.rgba, 10);
        frame.delay = 8; // 80ms per frame (~12.5 FPS, ~2.9s per 360° loop)
        encoder.write_frame(&frame)?;
    }

    println!(
        "[render_3d_turntable] Wrote {} ({} frames) in {:.2}s",
        gif_path.display(),
        n_frames,
        t0.elapsed().as_secs_f32()
    );
    Ok(())
}

fn draw_rect_outline(img: &mut RgbaImage, x0: u32, y0: u32, w: u32, h: u32, col: Rgba<u8>) {
    for x in x0..(x0 + w) {
        img.put_pixel(x, y0, col);
        img.put_pixel(x, y0 + h - 1, col);
    }
    for y in y0..(y0 + h) {
        img.put_pixel(x0, y, col);
        img.put_pixel(x0 + w - 1, y, col);
    }
}

fn draw_badge(img: &mut RgbaImage, x0: u32, y0: u32, text: &str) {
    let scale = 2u32;
    let pad_x = 8u32;
    let pad_y = 5u32;
    let glyph_w = 6 * scale;
    let bw = text.len() as u32 * glyph_w + pad_x * 2;
    let bh = 7 * scale + pad_y * 2;
    for dy in 0..bh {
        for dx in 0..bw {
            if x0 + dx < img.width() && y0 + dy < img.height() {
                img.put_pixel(x0 + dx, y0 + dy, Rgba([44, 42, 68, 255]));
            }
        }
    }
    for (ci, ch) in text.chars().enumerate() {
        let bits = glyph_5x7(ch);
        let cx = x0 + pad_x + ci as u32 * glyph_w;
        let cy = y0 + pad_y;
        for (row, &mask) in bits.iter().enumerate() {
            for col in 0..5 {
                if (mask >> (4 - col)) & 1 == 1 {
                    for sy in 0..scale {
                        for sx in 0..scale {
                            let px = cx + col * scale + sx;
                            let py = cy + row as u32 * scale + sy;
                            if px < img.width() && py < img.height() {
                                img.put_pixel(px, py, Rgba([244, 245, 255, 255]));
                            }
                        }
                    }
                }
            }
        }
    }
}

fn glyph_5x7(c: char) -> [u8; 7] {
    match c {
        '0' => [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
        '1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        '2' => [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111],
        '3' => [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110],
        '4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        '5' => [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
        '6' => [0b01110, 0b10000, 0b11110, 0b10001, 0b10001, 0b10001, 0b01110],
        '7' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000],
        '8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        '9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00001, 0b01110],
        'D' => [0b11110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11110],
        'E' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111],
        'G' => [0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01110],
        _ => [0; 7],
    }
}
