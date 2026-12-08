//! `studio-rig-3d` — Native 3D Stylized Anime glTF/GLB & Genshin-Style NPR Engine.
//!
//! Modules:
//! - [`math`]: Self-contained column-major `Mat4`, `Quat`, `DualQuat`, `Vec2`/`Vec3`/`Vec4`.
//! - [`glb`]: glTF 2.0 / GLB binary parser, bounds/NaN validator, texture & skin loader.
//! - [`skeleton`]: 3D FK, LBS & Dual-Quaternion Skinning, and VRM-style SpringBone physics.
//! - [`npr_gl`]: OpenGL 3.3 Core Genshin/Endfield-style 3D Anime NPR shaders (+ optional `glow` backend).
//! - [`software_renderer`]: CPU perspective 3D Z-buffer NPR rasterizer with 2x2 SSAA.

pub mod glb;
pub mod math;
pub mod npr_gl;
pub mod skeleton;
pub mod software_renderer;

pub use glb::{FaceUvRect, GlbAsset, GlbError, MeshPrimitive, Node, Skin, Texture2D};
pub use math::{DualQuat, Mat4, Quat, Vec2, Vec3, Vec4};
pub use npr_gl::NprMaterialParams;
pub use skeleton::{skin_primitive, SkeletonPose, SkinningMode, SpringBoneJoint, SpringCollider};
pub use software_renderer::{render_mesh_npr, Camera3D, Framebuffer, RenderConfig};
