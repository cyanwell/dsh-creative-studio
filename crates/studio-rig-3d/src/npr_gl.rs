//! OpenGL 3.3 Core Genshin/Endfield-Style 3D Anime NPR Shaders & Optional `glow` Renderer.
//!
//! Two-pass stylized anime NPR pipeline:
//!   - Pass 1 (Inverted-Hull Back-Face Cartoon Outline):
//!       Extrudes vertices along welded smooth normals scaled by view distance &
//!       thickness (`GL_CULL_FACE` with `GL_FRONT` culled so back faces form crisp
//!       ink outlines around silhouettes and interior creases).
//!   - Pass 2 (Stylized Anime Toon + Clean Face SDF Shadow + Fresnel Rim + 2D Expression Overlay):
//!       * Stepped cel-shading Toon Ramp with warm/cool anime shadow tint (never muddy gray)
//!       * Clean Face SDF shadow region protection (eliminates harsh nose/cheek shadows)
//!       * Directional Fresnel rim light along backlit silhouettes
//!       * Dynamic 2D Expression Atlas UV Overlay slot (`u_expr_tex`, `u_expr_uv_rect`, `u_expr_blend`)
//!         allowing crisp Live2D-style animated eyes/mouth to overlay cleanly onto the 3D face UV!

/// Pass 1 Vertex Shader: Inverted-Hull Cartoon Outline (OpenGL 3.3 Core).
pub const OUTLINE_VERTEX_SHADER: &str = r#"#version 330 core
layout(location = 0) in vec3 a_position;
layout(location = 1) in vec3 a_normal;
layout(location = 2) in vec2 a_uv;

uniform mat4 u_model;
uniform mat4 u_view;
uniform mat4 u_proj;
uniform float u_outline_width;

out vec2 v_uv;

void main() {
    vec4 world_pos = u_model * vec4(a_position, 1.0);
    vec3 world_nrm = normalize(mat3(u_model) * a_normal);
    vec4 view_pos = u_view * world_pos;
    // Distance-adaptive extrusion so outline stays consistent in screen space
    float dist_scale = clamp(-view_pos.z * 0.45, 0.55, 2.2);
    vec3 extruded = world_pos.xyz + world_nrm * (u_outline_width * dist_scale);
    v_uv = a_uv;
    gl_Position = u_proj * u_view * vec4(extruded, 1.0);
}
"#;

/// Pass 1 Fragment Shader: Tinted Anime Ink Outline (OpenGL 3.3 Core).
pub const OUTLINE_FRAGMENT_SHADER: &str = r#"#version 330 core
in vec2 v_uv;

uniform sampler2D u_base_tex;
uniform vec3 u_outline_tint;
uniform float u_outline_albedo_mix;

out vec4 frag_color;

void main() {
    vec3 base_col = texture(u_base_tex, v_uv).rgb;
    // Genshin-style tinted ink: darken local albedo and blend with deep plum-ink tint
    vec3 tinted = mix(u_outline_tint, base_col * u_outline_tint * 1.15, u_outline_albedo_mix);
    frag_color = vec4(tinted, 1.0);
}
"#;

/// Pass 2 Vertex Shader: Anime NPR Surface Pass (OpenGL 3.3 Core).
pub const NPR_VERTEX_SHADER: &str = r#"#version 330 core
layout(location = 0) in vec3 a_position;
layout(location = 1) in vec3 a_normal;
layout(location = 2) in vec2 a_uv;

uniform mat4 u_model;
uniform mat4 u_view;
uniform mat4 u_proj;

out vec3 v_world_pos;
out vec3 v_world_nrm;
out vec2 v_uv;

void main() {
    vec4 wp = u_model * vec4(a_position, 1.0);
    v_world_pos = wp.xyz;
    v_world_nrm = normalize(mat3(u_model) * a_normal);
    v_uv = a_uv;
    gl_Position = u_proj * u_view * wp;
}
"#;

/// Pass 2 Fragment Shader: Anime Toon Ramp + Clean Face SDF Shadow + Fresnel Rim + 2D Expression Overlay.
pub const NPR_FRAGMENT_SHADER: &str = r#"#version 330 core
in vec3 v_world_pos;
in vec3 v_world_nrm;
in vec2 v_uv;

uniform sampler2D u_base_tex;
uniform sampler2D u_face_sdf_tex;
uniform sampler2D u_expr_tex;

uniform vec3 u_light_dir;
uniform vec3 u_camera_pos;
uniform vec3 u_shadow_tint;
uniform vec3 u_rim_color;
uniform float u_rim_strength;
uniform float u_rim_power;
uniform float u_toon_threshold;
uniform float u_toon_feather;

// Clean face SDF protection & 2D dynamic expression overlay UV rect: (u_min, v_min, u_max, v_max)
uniform vec4 u_face_uv_rect;
uniform float u_use_face_sdf;
uniform float u_expr_blend;
uniform vec3 u_head_forward;
uniform vec3 u_head_right;

out vec4 frag_color;

void main() {
    vec4 base = texture(u_base_tex, v_uv);
    vec3 albedo = base.rgb;

    bool in_face = v_uv.x >= u_face_uv_rect.x && v_uv.x <= u_face_uv_rect.z
                && v_uv.y >= u_face_uv_rect.y && v_uv.y <= u_face_uv_rect.w;

    // 2D Dynamic Expression Atlas Overlay slot (crisp animated eyes/mouth on 3D face)
    if (in_face && u_expr_blend > 0.001) {
        vec2 face_uv = vec2(
            (v_uv.x - u_face_uv_rect.x) / max(u_face_uv_rect.z - u_face_uv_rect.x, 1e-5),
            (v_uv.y - u_face_uv_rect.y) / max(u_face_uv_rect.w - u_face_uv_rect.y, 1e-5)
        );
        vec4 expr = texture(u_expr_tex, face_uv);
        albedo = mix(albedo, expr.rgb, expr.a * u_expr_blend);
    }

    vec3 N = normalize(v_world_nrm);
    vec3 L = normalize(u_light_dir);
    vec3 V = normalize(u_camera_pos - v_world_pos);

    float lit_factor;
    if (in_face) {
        // Clean Genshin-style Face SDF Shadow: light azimuth vs head forward/right
        vec2 L_xz = normalize(vec2(dot(L, u_head_right), dot(L, u_head_forward)) + vec2(1e-5, 0.0));
        float front_lit = dot(L_xz, vec2(0.0, 1.0)) * 0.5 + 0.5;
        if (u_use_face_sdf > 0.5) {
            vec2 face_uv = vec2(
                (v_uv.x - u_face_uv_rect.x) / max(u_face_uv_rect.z - u_face_uv_rect.x, 1e-5),
                (v_uv.y - u_face_uv_rect.y) / max(u_face_uv_rect.w - u_face_uv_rect.y, 1e-5)
            );
            vec2 sdf_uv = (L_xz.x < 0.0) ? vec2(1.0 - face_uv.x, face_uv.y) : face_uv;
            float sdf_threshold = texture(u_face_sdf_tex, sdf_uv).r;
            lit_factor = smoothstep(sdf_threshold - 0.06, sdf_threshold + 0.06, front_lit);
        } else {
            // Soft clean face lighting that avoids harsh polygon shadow artifacts on cheeks
            lit_factor = mix(0.72, 1.0, smoothstep(0.15, 0.75, front_lit));
        }
    } else {
        // Half-Lambert Anime Toon Ramp (preserves rich hand-painted colors without crushing shadows)
        float ndl = dot(N, L) * 0.5 + 0.5;
        float main_band = smoothstep(u_toon_threshold - u_toon_feather, u_toon_threshold + u_toon_feather, ndl);
        float soft_band = smoothstep(u_toon_threshold - 0.25, u_toon_threshold + 0.15, ndl);
        lit_factor = mix(soft_band * 0.35, 1.0, main_band);
    }

    vec3 shadow_col = albedo * u_shadow_tint;
    vec3 lit_col = albedo * 1.03;
    vec3 color = mix(shadow_col, lit_col, lit_factor);

    // Fresnel Rim Light gated toward light side
    float ndv = clamp(dot(N, V), 0.0, 1.0);
    float fresnel = pow(1.0 - ndv, u_rim_power);
    float rim_gate = smoothstep(0.15, 0.85, dot(N, L) * 0.5 + 0.5);
    color += u_rim_color * (fresnel * u_rim_strength * rim_gate);

    frag_color = vec4(clamp(color, 0.0, 1.0), base.a);
}
"#;

/// Uniform parameter block shared by both the OpenGL 3.3 NPR shader and CPU software rasterizer.
#[derive(Debug, Clone)]
pub struct NprMaterialParams {
    pub light_dir: [f32; 3],
    pub shadow_tint: [f32; 3],
    pub rim_color: [f32; 3],
    pub rim_strength: f32,
    pub rim_power: f32,
    pub toon_threshold: f32,
    pub toon_feather: f32,
    pub outline_width: f32,
    pub outline_tint: [f32; 3],
    pub outline_albedo_mix: f32,
    pub expr_blend: f32,
}

impl Default for NprMaterialParams {
    fn default() -> Self {
        Self {
            // Classic 3/4 upper-front anime key light
            light_dir: [0.38, 0.55, 0.74],
            // Cool-lavender anime shadow tint (keeps pastel blue/pink hair luminous!)
            shadow_tint: [0.80, 0.78, 0.89],
            // Crisp starry sky-white Fresnel rim light
            rim_color: [0.88, 0.91, 1.0],
            rim_strength: 0.26,
            rim_power: 3.2,
            toon_threshold: 0.44,
            toon_feather: 0.08,
            // Delicate hand-drawn anime contour width (in world meters)
            outline_width: 0.0038,
            outline_tint: [0.24, 0.20, 0.34],
            outline_albedo_mix: 0.48,
            expr_blend: 0.0,
        }
    }
}

#[cfg(feature = "gl-renderer")]
pub mod gl {
    use super::*;
    use glow::HasContext;

    pub struct GlNprPrograms {
        pub outline_program: glow::Program,
        pub npr_program: glow::Program,
    }

    impl GlNprPrograms {
        pub unsafe fn compile(gl: &glow::Context) -> Result<Self, String> {
            let outline_program = compile_program(gl, OUTLINE_VERTEX_SHADER, OUTLINE_FRAGMENT_SHADER)?;
            let npr_program = compile_program(gl, NPR_VERTEX_SHADER, NPR_FRAGMENT_SHADER)?;
            Ok(Self {
                outline_program,
                npr_program,
            })
        }

        pub unsafe fn destroy(&self, gl: &glow::Context) {
            gl.delete_program(self.outline_program);
            gl.delete_program(self.npr_program);
        }
    }

    unsafe fn compile_program(gl: &glow::Context, vs_src: &str, fs_src: &str) -> Result<glow::Program, String> {
        let program = gl.create_program()?;
        let vs = compile_shader(gl, glow::VERTEX_SHADER, vs_src)?;
        let fs = compile_shader(gl, glow::FRAGMENT_SHADER, fs_src)?;
        gl.attach_shader(program, vs);
        gl.attach_shader(program, fs);
        gl.link_program(program);
        let ok = gl.get_program_link_status(program);
        let log = gl.get_program_info_log(program);
        gl.detach_shader(program, vs);
        gl.detach_shader(program, fs);
        gl.delete_shader(vs);
        gl.delete_shader(fs);
        if !ok {
            gl.delete_program(program);
            return Err(format!("GL program link failed: {log}"));
        }
        Ok(program)
    }

    unsafe fn compile_shader(gl: &glow::Context, kind: u32, src: &str) -> Result<glow::Shader, String> {
        let shader = gl.create_shader(kind)?;
        gl.shader_source(shader, src);
        gl.compile_shader(shader);
        if !gl.get_shader_compile_status(shader) {
            let log = gl.get_shader_info_log(shader);
            gl.delete_shader(shader);
            return Err(format!("GL shader compile failed: {log}"));
        }
        Ok(shader)
    }
}
