//! High-Quality CPU Perspective 3D Z-Buffer Anime NPR Rasterizer.
//!
//! Mirrors the exact two-pass Genshin/Endfield-style shading math in `npr_gl.rs`:
//!   - Pass 1: Inverted-Hull Back-Face Cartoon Outline (extruded along smooth normals)
//!   - Pass 2: Perspective-correct textured Anime Toon Ramp + Clean Face SDF Shadow +
//!             Fresnel Rim Light + 2D Dynamic Expression Atlas Overlay slot
//!   - Bilinear texture sampling and optional 2x2 SSAA downsampling for crisp edges!

use crate::glb::{FaceUvRect, MeshPrimitive, Texture2D};
use crate::math::{Mat4, Vec2, Vec3, Vec4};
use crate::npr_gl::NprMaterialParams;

#[derive(Debug, Clone)]
pub struct Camera3D {
    pub eye: Vec3,
    pub target: Vec3,
    pub up: Vec3,
    pub fov_y_deg: f32,
    pub near: f32,
    pub far: f32,
}

impl Camera3D {
    /// Create a turntable orbit camera framing a character bounding box cleanly from `yaw_deg`.
    pub fn orbit_bounds(
        min: Vec3,
        max: Vec3,
        yaw_deg: f32,
        pitch_deg: f32,
        fov_y_deg: f32,
        margin: f32,
    ) -> Self {
        let center = (min + max) * 0.5;
        let extent = max - min;
        let radius = extent.y.max(extent.x).max(extent.z) * 0.5;
        let half_fov = (fov_y_deg * 0.5).to_radians();
        let dist = (radius * margin) / half_fov.tan().max(0.15);

        let yaw = yaw_deg.to_radians();
        let pitch = pitch_deg.to_radians();
        let cp = pitch.cos();
        let offset = Vec3::new(yaw.sin() * cp, pitch.sin(), yaw.cos() * cp) * dist;

        Self {
            eye: center + offset,
            target: center,
            up: Vec3::Y,
            fov_y_deg,
            near: (dist * 0.1).max(0.05),
            far: dist * 4.0 + 4.0,
        }
    }

    pub fn view_matrix(&self) -> Mat4 {
        Mat4::look_at_rh(self.eye, self.target, self.up)
    }

    pub fn proj_matrix(&self, aspect: f32) -> Mat4 {
        Mat4::perspective_rh_gl(self.fov_y_deg.to_radians(), aspect, self.near, self.far)
    }
}

#[derive(Debug, Clone)]
pub struct RenderConfig {
    pub width: u32,
    pub height: u32,
    /// Super-sampling factor: 2 = 2x2 SSAA (sharp anime outlines & zero jagged edges).
    pub ssaa: u32,
    pub bg_top: [u8; 3],
    pub bg_bottom: [u8; 3],
    pub enable_outline: bool,
    pub npr: NprMaterialParams,
    pub face_uv_rect: Option<FaceUvRect>,
}

impl Default for RenderConfig {
    fn default() -> Self {
        Self {
            width: 512,
            height: 768,
            ssaa: 2,
            // Soft clean studio lavender-ivory vertical gradient
            bg_top: [243, 244, 252],
            bg_bottom: [224, 226, 240],
            enable_outline: true,
            npr: NprMaterialParams::default(),
            face_uv_rect: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Framebuffer {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Framebuffer {
    pub fn to_image(&self) -> image::RgbaImage {
        image::RgbaImage::from_raw(self.width, self.height, self.rgba.clone())
            .expect("Framebuffer dimensions match RGBA buffer length")
    }
}

#[derive(Clone, Copy)]
struct ProjectedVert {
    sx: f32,
    sy: f32,
    ndc_z: f32,
    inv_w: f32,
    world_pos: Vec3,
    world_nrm: Vec3,
    uv: Vec2,
    valid: bool,
}

/// Render a mesh primitive (with optional posed positions/normals and optional 2D expression overlay)
/// into an RGBA8 `Framebuffer` with 2x2 SSAA antialiasing.
pub fn render_mesh_npr(
    primitive: &MeshPrimitive,
    posed_positions: Option<&[Vec3]>,
    posed_normals: Option<&[Vec3]>,
    base_texture: Option<&Texture2D>,
    expr_overlay: Option<&Texture2D>,
    camera: &Camera3D,
    config: &RenderConfig,
) -> Framebuffer {
    let ssaa = config.ssaa.clamp(1, 2);
    let rw = config.width * ssaa;
    let rh = config.height * ssaa;
    let aspect = rw as f32 / rh.max(1) as f32;

    let view = camera.view_matrix();
    let proj = camera.proj_matrix(aspect);
    let vp = proj.mul_mat4(&view);

    let positions = posed_positions.unwrap_or(&primitive.positions);
    let normals = posed_normals.unwrap_or(&primitive.normals);
    let uvs = &primitive.texcoords;
    let indices = &primitive.indices;

    // Initialize studio gradient backdrop + depth buffer
    let mut color_buf = vec![0u8; (rw * rh * 4) as usize];
    let mut depth_buf = vec![f32::INFINITY; (rw * rh) as usize];

    for y in 0..rh {
        let t = y as f32 / (rh.saturating_sub(1).max(1)) as f32;
        let r = lerp_u8(config.bg_top[0], config.bg_bottom[0], t);
        let g = lerp_u8(config.bg_top[1], config.bg_bottom[1], t);
        let b = lerp_u8(config.bg_top[2], config.bg_bottom[2], t);
        let row_off = (y * rw * 4) as usize;
        for x in 0..rw as usize {
            let idx = row_off + x * 4;
            color_buf[idx] = r;
            color_buf[idx + 1] = g;
            color_buf[idx + 2] = b;
            color_buf[idx + 3] = 255;
        }
    }

    let npr = &config.npr;
    let light_dir = Vec3::from_array(npr.light_dir).normalize_or(Vec3::new(0.4, 0.5, 0.75));
    let shadow_tint = Vec3::from_array(npr.shadow_tint);
    let rim_color = Vec3::from_array(npr.rim_color);
    let outline_tint = Vec3::from_array(npr.outline_tint);

    // -----------------------------------------------------------------------
    // Pass 1: Inverted-Hull Back-Face Cartoon Outline
    // -----------------------------------------------------------------------
    if config.enable_outline && npr.outline_width > 1e-6 {
        let mut outline_verts = Vec::with_capacity(positions.len());
        for i in 0..positions.len() {
            let wp = positions[i];
            let wn = normals[i].normalize_or(Vec3::Z);
            let vp_eye = view.transform_point(wp);
            let dist_scale = (-vp_eye.z * 0.45).clamp(0.55, 2.2);
            let extruded = wp + wn * (npr.outline_width * dist_scale);
            outline_verts.push(project_vertex(extruded, wn, uvs[i], &vp, rw, rh));
        }

        for tri in indices.chunks_exact(3) {
            let v0 = outline_verts[tri[0] as usize];
            let v1 = outline_verts[tri[1] as usize];
            let v2 = outline_verts[tri[2] as usize];
            if !v0.valid || !v1.valid || !v2.valid {
                continue;
            }
            // With edge_fn(a,b,c) = (c-a)x(b-a) in Y-down screen space:
            //   front-facing CCW triangles have edge_fn(v0,v1,v2) > 0,
            //   back-facing triangles have edge_fn(v0,v2,v1) > 0!
            // Inverted-hull Pass 1 renders BACK-facing extruded triangles.
            let area = edge_fn(v0.sx, v0.sy, v2.sx, v2.sy, v1.sx, v1.sy);
            if area <= 1e-4 {
                continue;
            }
            rasterize_triangle(
                v0, v2, v1, area, rw, rh, &mut color_buf, &mut depth_buf,
                |uv, _wp, _wn| {
                    let base = sample_tex(base_texture, uv.x, uv.y);
                    let r = lerp_f32(outline_tint.x, base[0] * outline_tint.x * 1.15, npr.outline_albedo_mix);
                    let g = lerp_f32(outline_tint.y, base[1] * outline_tint.y * 1.15, npr.outline_albedo_mix);
                    let b = lerp_f32(outline_tint.z, base[2] * outline_tint.z * 1.15, npr.outline_albedo_mix);
                    [to_u8(r), to_u8(g), to_u8(b), 255]
                },
            );
        }
    }

    // -----------------------------------------------------------------------
    // Pass 2: Front-Facing Stylized Anime NPR Surface Pass
    // -----------------------------------------------------------------------
    let mut main_verts = Vec::with_capacity(positions.len());
    for i in 0..positions.len() {
        let wp = positions[i];
        let wn = normals[i].normalize_or(Vec3::Z);
        main_verts.push(project_vertex(wp, wn, uvs[i], &vp, rw, rh));
    }

    let face_rect = config.face_uv_rect;
    let cam_eye = camera.eye;

    for tri in indices.chunks_exact(3) {
        let v0 = main_verts[tri[0] as usize];
        let v1 = main_verts[tri[1] as usize];
        let v2 = main_verts[tri[2] as usize];
        if !v0.valid || !v1.valid || !v2.valid {
            continue;
        }
        // Front-facing CCW triangles have edge_fn(v0, v1, v2) > 0!
        let area = edge_fn(v0.sx, v0.sy, v1.sx, v1.sy, v2.sx, v2.sy);
        if area <= 1e-4 {
            continue;
        }

        rasterize_triangle(
            v0, v1, v2, area, rw, rh, &mut color_buf, &mut depth_buf,
            |uv, wp, wn| {
                let base = sample_tex(base_texture, uv.x, uv.y);
                let mut albedo = Vec3::new(base[0], base[1], base[2]);

                let in_face = face_rect.map_or(false, |fr| {
                    uv.x >= fr.u_min && uv.x <= fr.u_max && uv.y >= fr.v_min && uv.y <= fr.v_max
                });

                // Optional 2D Dynamic Expression Atlas Overlay on the face UV rect
                if in_face && npr.expr_blend > 1e-3 {
                    if let (Some(expr), Some(fr)) = (expr_overlay, face_rect) {
                        let fu = (uv.x - fr.u_min) / (fr.u_max - fr.u_min).max(1e-5);
                        let fv = (uv.y - fr.v_min) / (fr.v_max - fr.v_min).max(1e-5);
                        let ec = expr.sample_bilinear(fu, fv);
                        let a = (ec[3] * npr.expr_blend).clamp(0.0, 1.0);
                        albedo = albedo.lerp(Vec3::new(ec[0], ec[1], ec[2]), a);
                    }
                }

                let n = wn.normalize_or(Vec3::Z);
                let v_dir = (cam_eye - wp).normalize_or(Vec3::Z);

                let lit_factor = if in_face {
                    // Clean face lighting: avoids harsh nose/cheek cel shadow artifacts
                    let front_lit = (light_dir.z * 0.5 + 0.5).clamp(0.0, 1.0);
                    lerp_f32(0.78, 1.0, smoothstep(0.15, 0.75, front_lit))
                } else {
                    // Half-Lambert stepped Anime Toon Ramp
                    let ndl = n.dot(light_dir) * 0.5 + 0.5;
                    let main_band = smoothstep(
                        npr.toon_threshold - npr.toon_feather,
                        npr.toon_threshold + npr.toon_feather,
                        ndl,
                    );
                    let soft_band = smoothstep(npr.toon_threshold - 0.25, npr.toon_threshold + 0.15, ndl);
                    lerp_f32(soft_band * 0.38, 1.0, main_band)
                };

                let shadow_col = albedo.mul_elem(shadow_tint);
                let lit_col = albedo * 1.02;
                let mut col = shadow_col.lerp(lit_col, lit_factor);

                // Fresnel Rim Light gated by light hemisphere
                let ndv = n.dot(v_dir).clamp(0.0, 1.0);
                let fresnel = (1.0 - ndv).powf(npr.rim_power);
                let rim_gate = smoothstep(0.15, 0.85, n.dot(light_dir) * 0.5 + 0.5);
                col += rim_color * (fresnel * npr.rim_strength * rim_gate);

                [to_u8(col.x), to_u8(col.y), to_u8(col.z), 255]
            },
        );
    }

    // Downsample 2x2 SSAA if enabled
    if ssaa == 1 {
        return Framebuffer {
            width: config.width,
            height: config.height,
            rgba: color_buf,
        };
    }

    let out_w = config.width;
    let out_h = config.height;
    let mut down = vec![0u8; (out_w * out_h * 4) as usize];
    for y in 0..out_h {
        for x in 0..out_w {
            let mut acc = [0u32; 4];
            for sy in 0..2 {
                let py = y * 2 + sy;
                for sx in 0..2 {
                    let px = x * 2 + sx;
                    let idx = ((py * rw + px) * 4) as usize;
                    acc[0] += color_buf[idx] as u32;
                    acc[1] += color_buf[idx + 1] as u32;
                    acc[2] += color_buf[idx + 2] as u32;
                    acc[3] += color_buf[idx + 3] as u32;
                }
            }
            let out_idx = ((y * out_w + x) * 4) as usize;
            down[out_idx] = (acc[0] / 4) as u8;
            down[out_idx + 1] = (acc[1] / 4) as u8;
            down[out_idx + 2] = (acc[2] / 4) as u8;
            down[out_idx + 3] = (acc[3] / 4) as u8;
        }
    }

    Framebuffer {
        width: out_w,
        height: out_h,
        rgba: down,
    }
}

#[inline]
fn project_vertex(wp: Vec3, wn: Vec3, uv: Vec2, vp: &Mat4, rw: u32, rh: u32) -> ProjectedVert {
    let clip = vp.mul_vec4(Vec4::new(wp.x, wp.y, wp.z, 1.0));
    if clip.w <= 1e-4 {
        return ProjectedVert {
            sx: 0.0,
            sy: 0.0,
            ndc_z: 2.0,
            inv_w: 0.0,
            world_pos: wp,
            world_nrm: wn,
            uv,
            valid: false,
        };
    }
    let inv_w = 1.0 / clip.w;
    let ndc_x = clip.x * inv_w;
    let ndc_y = clip.y * inv_w;
    let ndc_z = clip.z * inv_w;
    let sx = (ndc_x * 0.5 + 0.5) * rw as f32;
    let sy = (1.0 - (ndc_y * 0.5 + 0.5)) * rh as f32;
    ProjectedVert {
        sx,
        sy,
        ndc_z,
        inv_w,
        world_pos: wp,
        world_nrm: wn,
        uv,
        valid: ndc_z >= -1.0 && ndc_z <= 1.0,
    }
}

#[inline]
fn edge_fn(ax: f32, ay: f32, bx: f32, by: f32, cx: f32, cy: f32) -> f32 {
    (cx - ax) * (by - ay) - (cy - ay) * (bx - ax)
}

#[allow(clippy::too_many_arguments)]
fn rasterize_triangle<F>(
    v0: ProjectedVert,
    v1: ProjectedVert,
    v2: ProjectedVert,
    area: f32,
    rw: u32,
    rh: u32,
    color_buf: &mut [u8],
    depth_buf: &mut [f32],
    shade: F,
) where
    F: Fn(Vec2, Vec3, Vec3) -> [u8; 4],
{
    let min_x = v0.sx.min(v1.sx).min(v2.sx).floor().max(0.0) as i32;
    let max_x = v0.sx.max(v1.sx).max(v2.sx).ceil().min((rw - 1) as f32) as i32;
    let min_y = v0.sy.min(v1.sy).min(v2.sy).floor().max(0.0) as i32;
    let max_y = v0.sy.max(v1.sy).max(v2.sy).ceil().min((rh - 1) as f32) as i32;

    if min_x > max_x || min_y > max_y {
        return;
    }

    let inv_area = 1.0 / area;

    // Pre-divide attributes by clip.w for perspective-correct interpolation
    let uv0 = Vec2::new(v0.uv.x * v0.inv_w, v0.uv.y * v0.inv_w);
    let uv1 = Vec2::new(v1.uv.x * v1.inv_w, v1.uv.y * v1.inv_w);
    let uv2 = Vec2::new(v2.uv.x * v2.inv_w, v2.uv.y * v2.inv_w);

    let wp0 = v0.world_pos * v0.inv_w;
    let wp1 = v1.world_pos * v1.inv_w;
    let wp2 = v2.world_pos * v2.inv_w;

    let wn0 = v0.world_nrm * v0.inv_w;
    let wn1 = v1.world_nrm * v1.inv_w;
    let wn2 = v2.world_nrm * v2.inv_w;

    for y in min_y..=max_y {
        let py = y as f32 + 0.5;
        let row_pix = (y as u32 * rw) as usize;
        for x in min_x..=max_x {
            let px = x as f32 + 0.5;
            let w0 = edge_fn(v1.sx, v1.sy, v2.sx, v2.sy, px, py);
            if w0 < 0.0 {
                continue;
            }
            let w1 = edge_fn(v2.sx, v2.sy, v0.sx, v0.sy, px, py);
            if w1 < 0.0 {
                continue;
            }
            let w2 = edge_fn(v0.sx, v0.sy, v1.sx, v1.sy, px, py);
            if w2 < 0.0 {
                continue;
            }

            let b0 = w0 * inv_area;
            let b1 = w1 * inv_area;
            let b2 = w2 * inv_area;

            let z = b0 * v0.ndc_z + b1 * v1.ndc_z + b2 * v2.ndc_z;
            let pix_idx = row_pix + x as usize;
            if z >= depth_buf[pix_idx] {
                continue;
            }
            depth_buf[pix_idx] = z;

            let inv_w = b0 * v0.inv_w + b1 * v1.inv_w + b2 * v2.inv_w;
            let w_corr = if inv_w.abs() > 1e-8 { 1.0 / inv_w } else { 1.0 };

            let uv = Vec2::new(
                (b0 * uv0.x + b1 * uv1.x + b2 * uv2.x) * w_corr,
                (b0 * uv0.y + b1 * uv1.y + b2 * uv2.y) * w_corr,
            );
            let wp = (wp0 * b0 + wp1 * b1 + wp2 * b2) * w_corr;
            let wn = (wn0 * b0 + wn1 * b1 + wn2 * b2) * w_corr;

            let rgba = shade(uv, wp, wn);
            let c_idx = pix_idx * 4;
            color_buf[c_idx] = rgba[0];
            color_buf[c_idx + 1] = rgba[1];
            color_buf[c_idx + 2] = rgba[2];
            color_buf[c_idx + 3] = rgba[3];
        }
    }
}

#[inline]
fn sample_tex(tex: Option<&Texture2D>, u: f32, v: f32) -> [f32; 4] {
    if let Some(t) = tex {
        t.sample_bilinear(u, v)
    } else {
        [0.85, 0.85, 0.92, 1.0]
    }
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0).max(1e-6)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn lerp_f32(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[inline]
fn lerp_u8(a: u8, b: u8, t: f32) -> u8 {
    (a as f32 + (b as f32 - a as f32) * t).round().clamp(0.0, 255.0) as u8
}

#[inline]
fn to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}
