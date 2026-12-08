//! Complete glTF 2.0 / GLB binary parser and validator.
//!
//! Parses GLB v2 containers (JSON chunk + BIN chunk), validates buffer bounds and
//! numeric finiteness, extracts mesh attributes (`POSITION`, `NORMAL`, `TEXCOORD_0`,
//! `JOINTS_0`, `WEIGHTS_0`, triangle indices), decodes embedded PNG/JPEG/WebP textures,
//! and reconstructs node hierarchies and skeletal skins.

use crate::math::{Mat4, Quat, Vec2, Vec3};
use serde::Deserialize;
use std::path::Path;
use thiserror::Error;

const GLB_MAGIC: u32 = 0x4654_6C67; // "glTF"
const CHUNK_JSON: u32 = 0x4E4F_534A; // "JSON"
const CHUNK_BIN: u32 = 0x004E_4942; // "BIN\0"

#[derive(Debug, Error)]
pub enum GlbError {
    #[error("I/O error reading GLB: {0}")]
    Io(#[from] std::io::Error),
    #[error("GLB file is truncated or too small ({0} bytes)")]
    Truncated(usize),
    #[error("Invalid GLB magic header: 0x{0:08X} (expected 0x46546C67)")]
    InvalidMagic(u32),
    #[error("Unsupported glTF version: {0} (expected 2)")]
    UnsupportedVersion(u32),
    #[error("Missing JSON chunk in GLB container")]
    MissingJsonChunk,
    #[error("JSON parse error in glTF document: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Chunk/BufferView/Accessor out of bounds: {0}")]
    OutOfBounds(String),
    #[error("Unsupported accessor format: {0}")]
    UnsupportedFormat(String),
    #[error("Invalid geometry data (NaN/Inf or bad index): {0}")]
    InvalidData(String),
    #[error("Failed to decode embedded texture image: {0}")]
    ImageDecode(#[from] image::ImageError),
}

#[derive(Debug, Clone, Copy)]
pub struct FaceUvRect {
    pub u_min: f32,
    pub v_min: f32,
    pub u_max: f32,
    pub v_max: f32,
}

#[derive(Debug, Clone)]
pub struct Texture2D {
    pub width: u32,
    pub height: u32,
    /// Row-major RGBA8 pixels (top-left origin matching glTF UV v=0 at top).
    pub rgba: Vec<u8>,
}

impl Texture2D {
    pub fn sample_bilinear(&self, u: f32, v: f32) -> [f32; 4] {
        if self.width == 0 || self.height == 0 {
            return [1.0, 1.0, 1.0, 1.0];
        }
        let u = u.clamp(0.0, 1.0);
        let v = v.clamp(0.0, 1.0);
        let fx = u * (self.width - 1) as f32;
        let fy = v * (self.height - 1) as f32;
        let x0 = (fx.floor() as u32).min(self.width - 1);
        let y0 = (fy.floor() as u32).min(self.height - 1);
        let x1 = (x0 + 1).min(self.width - 1);
        let y1 = (y0 + 1).min(self.height - 1);
        let tx = fx - x0 as f32;
        let ty = fy - y0 as f32;

        let fetch = |x: u32, y: u32| -> [f32; 4] {
            let idx = ((y * self.width + x) * 4) as usize;
            [
                self.rgba[idx] as f32 / 255.0,
                self.rgba[idx + 1] as f32 / 255.0,
                self.rgba[idx + 2] as f32 / 255.0,
                self.rgba[idx + 3] as f32 / 255.0,
            ]
        };

        let c00 = fetch(x0, y0);
        let c10 = fetch(x1, y0);
        let c01 = fetch(x0, y1);
        let c11 = fetch(x1, y1);

        let mut out = [0.0f32; 4];
        for i in 0..4 {
            let top = c00[i] + (c10[i] - c00[i]) * tx;
            let bot = c01[i] + (c11[i] - c01[i]) * tx;
            out[i] = top + (bot - top) * ty;
        }
        out
    }
}

#[derive(Debug, Clone)]
pub struct Node {
    pub name: String,
    pub parent: Option<usize>,
    pub children: Vec<usize>,
    pub translation: Vec3,
    pub rotation: Quat,
    pub scale: Vec3,
    pub matrix: Option<Mat4>,
    pub mesh: Option<usize>,
    pub skin: Option<usize>,
}

impl Node {
    pub fn local_matrix(&self) -> Mat4 {
        if let Some(m) = self.matrix {
            m
        } else {
            Mat4::from_trs(self.translation, self.rotation, self.scale)
        }
    }
}

#[derive(Debug, Clone)]
pub struct Skin {
    pub name: String,
    pub joints: Vec<usize>,
    pub inverse_bind_matrices: Vec<Mat4>,
    pub skeleton_root: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct MeshPrimitive {
    pub positions: Vec<Vec3>,
    pub normals: Vec<Vec3>,
    pub texcoords: Vec<Vec2>,
    pub joints: Vec<[u16; 4]>,
    pub weights: Vec<[f32; 4]>,
    pub indices: Vec<u32>,
    pub base_color_texture: Option<usize>,
}

impl MeshPrimitive {
    pub fn bounds(&self) -> (Vec3, Vec3) {
        let mut mn = Vec3::new(f32::INFINITY, f32::INFINITY, f32::INFINITY);
        let mut mx = Vec3::new(f32::NEG_INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
        for &p in &self.positions {
            mn = mn.min(p);
            mx = mx.max(p);
        }
        (mn, mx)
    }

    pub fn triangle_count(&self) -> usize {
        self.indices.len() / 3
    }
}

#[derive(Debug, Clone)]
pub struct GlbAsset {
    pub generator: Option<String>,
    pub face_uv_rect: Option<FaceUvRect>,
    pub primitives: Vec<MeshPrimitive>,
    pub textures: Vec<Texture2D>,
    pub nodes: Vec<Node>,
    pub skins: Vec<Skin>,
}

impl GlbAsset {
    pub fn load_file<P: AsRef<Path>>(path: P) -> Result<Self, GlbError> {
        let bytes = std::fs::read(path)?;
        Self::from_glb_bytes(&bytes)
    }

    pub fn from_glb_bytes(bytes: &[u8]) -> Result<Self, GlbError> {
        if bytes.len() < 20 {
            return Err(GlbError::Truncated(bytes.len()));
        }
        let magic = u32::from_le_bytes(bytes[0..4].try_into().unwrap());
        if magic != GLB_MAGIC {
            return Err(GlbError::InvalidMagic(magic));
        }
        let version = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
        if version != 2 {
            return Err(GlbError::UnsupportedVersion(version));
        }
        let declared_len = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
        if declared_len > bytes.len() {
            return Err(GlbError::Truncated(bytes.len()));
        }

        let mut offset = 12usize;
        let mut json_slice: Option<&[u8]> = None;
        let mut bin_slice: &[u8] = &[];

        while offset + 8 <= declared_len {
            let chunk_len = u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap()) as usize;
            let chunk_type = u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().unwrap());
            offset += 8;
            if offset + chunk_len > declared_len {
                return Err(GlbError::OutOfBounds(format!(
                    "Chunk 0x{chunk_type:08X} length {chunk_len} exceeds GLB length {declared_len}"
                )));
            }
            let payload = &bytes[offset..offset + chunk_len];
            match chunk_type {
                CHUNK_JSON => json_slice = Some(payload),
                CHUNK_BIN => bin_slice = payload,
                _ => {} // Ignore unknown extension chunks per glTF 2.0 spec
            }
            offset += chunk_len;
        }

        let json_bytes = json_slice.ok_or(GlbError::MissingJsonChunk)?;
        let doc: GltfDoc = serde_json::from_slice(json_bytes)?;

        // Parse optional face_uv_rect metadata in asset.extras
        let face_uv_rect = doc
            .asset
            .extras
            .as_ref()
            .and_then(|e| e.get("face_uv_rect"))
            .and_then(|r| {
                Some(FaceUvRect {
                    u_min: r.get("u_min")?.as_f64()? as f32,
                    v_min: r.get("v_min")?.as_f64()? as f32,
                    u_max: r.get("u_max")?.as_f64()? as f32,
                    v_max: r.get("v_max")?.as_f64()? as f32,
                })
            });

        // Decode embedded textures
        let mut decoded_images: Vec<Texture2D> = Vec::new();
        for img_def in &doc.images {
            if let Some(bv_idx) = img_def.buffer_view {
                let raw = slice_buffer_view(&doc, bin_slice, bv_idx)?;
                let dyn_img = image::load_from_memory(raw)?;
                let rgba = dyn_img.to_rgba8();
                decoded_images.push(Texture2D {
                    width: rgba.width(),
                    height: rgba.height(),
                    rgba: rgba.into_raw(),
                });
            }
        }

        let mut textures: Vec<Texture2D> = Vec::new();
        for tex_def in &doc.textures {
            if let Some(src_idx) = tex_def.source {
                let img = decoded_images.get(src_idx).ok_or_else(|| {
                    GlbError::OutOfBounds(format!("texture.source {src_idx} out of range"))
                })?;
                textures.push(img.clone());
            }
        }

        // Parse nodes and link parents
        let mut nodes: Vec<Node> = doc
            .nodes
            .iter()
            .enumerate()
            .map(|(i, n)| Node {
                name: n.name.clone().unwrap_or_else(|| format!("Node_{i}")),
                parent: None,
                children: n.children.clone(),
                translation: n.translation.map(Vec3::from_array).unwrap_or(Vec3::ZERO),
                rotation: n
                    .rotation
                    .map(|r| Quat::new(r[0], r[1], r[2], r[3]).normalize())
                    .unwrap_or(Quat::IDENTITY),
                scale: n.scale.map(Vec3::from_array).unwrap_or(Vec3::ONE),
                matrix: n.matrix.map(Mat4::from_cols_array),
                mesh: n.mesh,
                skin: n.skin,
            })
            .collect();

        for pi in 0..nodes.len() {
            let children = nodes[pi].children.clone();
            for ci in children {
                if ci >= nodes.len() {
                    return Err(GlbError::OutOfBounds(format!("node child index {ci} out of range")));
                }
                nodes[ci].parent = Some(pi);
            }
        }

        // Parse skins
        let mut skins: Vec<Skin> = Vec::new();
        for (si, s) in doc.skins.iter().enumerate() {
            for &j in &s.joints {
                if j >= nodes.len() {
                    return Err(GlbError::OutOfBounds(format!("skin joint node {j} out of range")));
                }
            }
            let ibms = if let Some(acc_idx) = s.inverse_bind_matrices {
                read_mat4_accessor(&doc, bin_slice, acc_idx)?
            } else {
                vec![Mat4::IDENTITY; s.joints.len()]
            };
            if ibms.len() != s.joints.len() {
                return Err(GlbError::InvalidData(format!(
                    "skin {si} inverseBindMatrices count ({}) != joints count ({})",
                    ibms.len(),
                    s.joints.len()
                )));
            }
            skins.push(Skin {
                name: s.name.clone().unwrap_or_else(|| format!("Skin_{si}")),
                joints: s.joints.clone(),
                inverse_bind_matrices: ibms,
                skeleton_root: s.skeleton,
            });
        }

        // Parse mesh primitives
        let mut primitives = Vec::new();
        for mesh in &doc.meshes {
            for prim in &mesh.primitives {
                let pos_acc = prim.attributes.position.ok_or_else(|| {
                    GlbError::InvalidData("Mesh primitive missing POSITION attribute".into())
                })?;
                let positions = read_vec3_accessor(&doc, bin_slice, pos_acc)?;
                for (vi, p) in positions.iter().enumerate() {
                    if !p.is_finite() {
                        return Err(GlbError::InvalidData(format!("Non-finite POSITION at vertex {vi}")));
                    }
                }
                let n_verts = positions.len();

                let indices = if let Some(idx_acc) = prim.indices {
                    read_indices_accessor(&doc, bin_slice, idx_acc)?
                } else {
                    (0..n_verts as u32).collect()
                };
                if indices.len() % 3 != 0 {
                    return Err(GlbError::InvalidData(format!(
                        "Index count {} is not a multiple of 3",
                        indices.len()
                    )));
                }
                for &idx in &indices {
                    if (idx as usize) >= n_verts {
                        return Err(GlbError::OutOfBounds(format!(
                            "Triangle index {idx} >= vertex count {n_verts}"
                        )));
                    }
                }

                let normals = if let Some(nrm_acc) = prim.attributes.normal {
                    let mut ns = read_vec3_accessor(&doc, bin_slice, nrm_acc)?;
                    if ns.len() != n_verts {
                        return Err(GlbError::InvalidData("NORMAL length != POSITION length".into()));
                    }
                    for n in &mut ns {
                        *n = if n.is_finite() { n.normalize_or(Vec3::Z) } else { Vec3::Z };
                    }
                    ns
                } else {
                    compute_smooth_normals(&positions, &indices)
                };

                let texcoords = if let Some(uv_acc) = prim.attributes.texcoord_0 {
                    let uvs = read_vec2_accessor(&doc, bin_slice, uv_acc)?;
                    if uvs.len() != n_verts {
                        return Err(GlbError::InvalidData("TEXCOORD_0 length != POSITION length".into()));
                    }
                    uvs
                } else {
                    vec![Vec2::ZERO; n_verts]
                };

                let joints = if let Some(j_acc) = prim.attributes.joints_0 {
                    let js = read_joints_accessor(&doc, bin_slice, j_acc)?;
                    if js.len() != n_verts {
                        return Err(GlbError::InvalidData("JOINTS_0 length != POSITION length".into()));
                    }
                    js
                } else {
                    vec![[0u16; 4]; n_verts]
                };

                let weights = if let Some(w_acc) = prim.attributes.weights_0 {
                    let ws = read_weights_accessor(&doc, bin_slice, w_acc)?;
                    if ws.len() != n_verts {
                        return Err(GlbError::InvalidData("WEIGHTS_0 length != POSITION length".into()));
                    }
                    ws
                } else {
                    vec![[1.0, 0.0, 0.0, 0.0]; n_verts]
                };

                let base_color_texture = prim
                    .material
                    .and_then(|mi| doc.materials.get(mi))
                    .and_then(|m| m.pbr_metallic_roughness.as_ref())
                    .and_then(|pbr| pbr.base_color_texture.as_ref())
                    .map(|t| t.index);

                if let Some(ti) = base_color_texture {
                    if ti >= textures.len() {
                        return Err(GlbError::OutOfBounds(format!(
                            "baseColorTexture index {ti} out of range ({})",
                            textures.len()
                        )));
                    }
                }

                primitives.push(MeshPrimitive {
                    positions,
                    normals,
                    texcoords,
                    joints,
                    weights,
                    indices,
                    base_color_texture,
                });
            }
        }

        if primitives.is_empty() {
            return Err(GlbError::InvalidData("GLB contains zero mesh primitives".into()));
        }

        Ok(Self {
            generator: doc.asset.generator,
            face_uv_rect,
            primitives,
            textures,
            nodes,
            skins,
        })
    }
}

fn compute_smooth_normals(positions: &[Vec3], indices: &[u32]) -> Vec<Vec3> {
    let mut accum = vec![Vec3::ZERO; positions.len()];
    for tri in indices.chunks_exact(3) {
        let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
        let e1 = positions[i1] - positions[i0];
        let e2 = positions[i2] - positions[i0];
        let fnrm = e1.cross(e2);
        accum[i0] += fnrm;
        accum[i1] += fnrm;
        accum[i2] += fnrm;
    }
    accum.into_iter().map(|n| n.normalize_or(Vec3::Z)).collect()
}

// ---------------------------------------------------------------------------
// Internal serde structs & low-level binary accessor readers
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct GltfDoc {
    asset: GltfAssetMeta,
    #[serde(default)]
    nodes: Vec<GltfNode>,
    #[serde(default)]
    skins: Vec<GltfSkin>,
    #[serde(default)]
    meshes: Vec<GltfMesh>,
    #[serde(default)]
    materials: Vec<GltfMaterial>,
    #[serde(default)]
    textures: Vec<GltfTexture>,
    #[serde(default)]
    images: Vec<GltfImage>,
    #[serde(default)]
    accessors: Vec<GltfAccessor>,
    #[serde(default, rename = "bufferViews")]
    buffer_views: Vec<GltfBufferView>,
}

#[derive(Deserialize)]
struct GltfAssetMeta {
    generator: Option<String>,
    extras: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct GltfNode {
    name: Option<String>,
    #[serde(default)]
    children: Vec<usize>,
    translation: Option<[f32; 3]>,
    rotation: Option<[f32; 4]>,
    scale: Option<[f32; 3]>,
    matrix: Option<[f32; 16]>,
    mesh: Option<usize>,
    skin: Option<usize>,
}

#[derive(Deserialize)]
struct GltfSkin {
    name: Option<String>,
    #[serde(rename = "inverseBindMatrices")]
    inverse_bind_matrices: Option<usize>,
    skeleton: Option<usize>,
    #[serde(default)]
    joints: Vec<usize>,
}

#[derive(Deserialize)]
struct GltfMesh {
    #[serde(default)]
    primitives: Vec<GltfPrimitive>,
}

#[derive(Deserialize)]
struct GltfPrimitive {
    attributes: GltfAttributes,
    indices: Option<usize>,
    material: Option<usize>,
}

#[derive(Deserialize)]
struct GltfAttributes {
    #[serde(rename = "POSITION")]
    position: Option<usize>,
    #[serde(rename = "NORMAL")]
    normal: Option<usize>,
    #[serde(rename = "TEXCOORD_0")]
    texcoord_0: Option<usize>,
    #[serde(rename = "JOINTS_0")]
    joints_0: Option<usize>,
    #[serde(rename = "WEIGHTS_0")]
    weights_0: Option<usize>,
}

#[derive(Deserialize)]
struct GltfMaterial {
    #[serde(rename = "pbrMetallicRoughness")]
    pbr_metallic_roughness: Option<GltfPbr>,
}

#[derive(Deserialize)]
struct GltfPbr {
    #[serde(rename = "baseColorTexture")]
    base_color_texture: Option<GltfTextureInfo>,
}

#[derive(Deserialize)]
struct GltfTextureInfo {
    index: usize,
}

#[derive(Deserialize)]
struct GltfTexture {
    source: Option<usize>,
}

#[derive(Deserialize)]
struct GltfImage {
    #[serde(rename = "bufferView")]
    buffer_view: Option<usize>,
}

#[derive(Deserialize)]
struct GltfAccessor {
    #[serde(rename = "bufferView")]
    buffer_view: Option<usize>,
    #[serde(default, rename = "byteOffset")]
    byte_offset: usize,
    #[serde(rename = "componentType")]
    component_type: u32,
    count: usize,
    #[serde(rename = "type")]
    acc_type: String,
}

#[derive(Deserialize)]
struct GltfBufferView {
    #[serde(default, rename = "byteOffset")]
    byte_offset: usize,
    #[serde(rename = "byteLength")]
    byte_length: usize,
    #[serde(rename = "byteStride")]
    byte_stride: Option<usize>,
}

fn slice_buffer_view<'a>(doc: &GltfDoc, bin: &'a [u8], bv_idx: usize) -> Result<&'a [u8], GlbError> {
    let bv = doc
        .buffer_views
        .get(bv_idx)
        .ok_or_else(|| GlbError::OutOfBounds(format!("bufferView {bv_idx} out of range")))?;
    let end = bv
        .byte_offset
        .checked_add(bv.byte_length)
        .ok_or_else(|| GlbError::OutOfBounds("bufferView offset overflow".into()))?;
    if end > bin.len() {
        return Err(GlbError::OutOfBounds(format!(
            "bufferView {bv_idx} [{}, {end}] exceeds BIN length {}",
            bv.byte_offset,
            bin.len()
        )));
    }
    Ok(&bin[bv.byte_offset..end])
}

fn accessor_slice<'a>(
    doc: &GltfDoc,
    bin: &'a [u8],
    acc_idx: usize,
    expected_type: &str,
    elem_bytes: usize,
) -> Result<(&'a [u8], usize, usize, u32), GlbError> {
    let acc = doc
        .accessors
        .get(acc_idx)
        .ok_or_else(|| GlbError::OutOfBounds(format!("accessor {acc_idx} out of range")))?;
    if acc.acc_type != expected_type {
        return Err(GlbError::UnsupportedFormat(format!(
            "accessor {acc_idx} type '{}' != expected '{expected_type}'",
            acc.acc_type
        )));
    }
    let bv_idx = acc
        .buffer_view
        .ok_or_else(|| GlbError::UnsupportedFormat(format!("accessor {acc_idx} missing bufferView")))?;
    let bv = &doc.buffer_views[bv_idx];
    let bv_data = slice_buffer_view(doc, bin, bv_idx)?;
    let stride = bv.byte_stride.unwrap_or(elem_bytes);
    if stride < elem_bytes {
        return Err(GlbError::InvalidData(format!("byteStride {stride} < element size {elem_bytes}")));
    }
    let needed = if acc.count == 0 {
        0
    } else {
        acc.byte_offset + (acc.count - 1) * stride + elem_bytes
    };
    if needed > bv_data.len() {
        return Err(GlbError::OutOfBounds(format!(
            "accessor {acc_idx} needs {needed} bytes, bufferView has {}",
            bv_data.len()
        )));
    }
    Ok((&bv_data[acc.byte_offset..], acc.count, stride, acc.component_type))
}

fn read_f32(b: &[u8]) -> f32 {
    f32::from_le_bytes(b[0..4].try_into().unwrap())
}

fn read_vec2_accessor(doc: &GltfDoc, bin: &[u8], acc_idx: usize) -> Result<Vec<Vec2>, GlbError> {
    let (data, count, stride, ct) = accessor_slice(doc, bin, acc_idx, "VEC2", 8)?;
    if ct != 5126 {
        return Err(GlbError::UnsupportedFormat(format!("VEC2 componentType {ct} (expected FLOAT)")));
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let base = i * stride;
        out.push(Vec2::new(read_f32(&data[base..]), read_f32(&data[base + 4..])));
    }
    Ok(out)
}

fn read_vec3_accessor(doc: &GltfDoc, bin: &[u8], acc_idx: usize) -> Result<Vec<Vec3>, GlbError> {
    let (data, count, stride, ct) = accessor_slice(doc, bin, acc_idx, "VEC3", 12)?;
    if ct != 5126 {
        return Err(GlbError::UnsupportedFormat(format!("VEC3 componentType {ct} (expected FLOAT)")));
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let base = i * stride;
        out.push(Vec3::new(
            read_f32(&data[base..]),
            read_f32(&data[base + 4..]),
            read_f32(&data[base + 8..]),
        ));
    }
    Ok(out)
}

fn read_mat4_accessor(doc: &GltfDoc, bin: &[u8], acc_idx: usize) -> Result<Vec<Mat4>, GlbError> {
    let (data, count, stride, ct) = accessor_slice(doc, bin, acc_idx, "MAT4", 64)?;
    if ct != 5126 {
        return Err(GlbError::UnsupportedFormat(format!("MAT4 componentType {ct} (expected FLOAT)")));
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let base = i * stride;
        let mut flat = [0.0f32; 16];
        for k in 0..16 {
            flat[k] = read_f32(&data[base + k * 4..]);
        }
        out.push(Mat4::from_cols_array(flat));
    }
    Ok(out)
}

fn read_indices_accessor(doc: &GltfDoc, bin: &[u8], acc_idx: usize) -> Result<Vec<u32>, GlbError> {
    let acc = doc
        .accessors
        .get(acc_idx)
        .ok_or_else(|| GlbError::OutOfBounds(format!("index accessor {acc_idx} out of range")))?;
    let elem_bytes = match acc.component_type {
        5121 => 1, // UNSIGNED_BYTE
        5123 => 2, // UNSIGNED_SHORT
        5125 => 4, // UNSIGNED_INT
        ct => return Err(GlbError::UnsupportedFormat(format!("index componentType {ct}"))),
    };
    let (data, count, stride, ct) = accessor_slice(doc, bin, acc_idx, "SCALAR", elem_bytes)?;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let b = &data[i * stride..];
        let v = match ct {
            5121 => b[0] as u32,
            5123 => u16::from_le_bytes(b[0..2].try_into().unwrap()) as u32,
            5125 => u32::from_le_bytes(b[0..4].try_into().unwrap()),
            _ => unreachable!(),
        };
        out.push(v);
    }
    Ok(out)
}

fn read_joints_accessor(doc: &GltfDoc, bin: &[u8], acc_idx: usize) -> Result<Vec<[u16; 4]>, GlbError> {
    let acc = doc
        .accessors
        .get(acc_idx)
        .ok_or_else(|| GlbError::OutOfBounds(format!("joints accessor {acc_idx} out of range")))?;
    let elem_bytes = match acc.component_type {
        5121 => 4, // UNSIGNED_BYTE x4
        5123 => 8, // UNSIGNED_SHORT x4
        ct => return Err(GlbError::UnsupportedFormat(format!("JOINTS_0 componentType {ct}"))),
    };
    let (data, count, stride, ct) = accessor_slice(doc, bin, acc_idx, "VEC4", elem_bytes)?;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let b = &data[i * stride..];
        let j = match ct {
            5121 => [b[0] as u16, b[1] as u16, b[2] as u16, b[3] as u16],
            5123 => [
                u16::from_le_bytes(b[0..2].try_into().unwrap()),
                u16::from_le_bytes(b[2..4].try_into().unwrap()),
                u16::from_le_bytes(b[4..6].try_into().unwrap()),
                u16::from_le_bytes(b[6..8].try_into().unwrap()),
            ],
            _ => unreachable!(),
        };
        out.push(j);
    }
    Ok(out)
}

fn read_weights_accessor(doc: &GltfDoc, bin: &[u8], acc_idx: usize) -> Result<Vec<[f32; 4]>, GlbError> {
    let acc = doc
        .accessors
        .get(acc_idx)
        .ok_or_else(|| GlbError::OutOfBounds(format!("weights accessor {acc_idx} out of range")))?;
    let elem_bytes = match acc.component_type {
        5121 => 4,  // UNSIGNED_BYTE normalized
        5123 => 8,  // UNSIGNED_SHORT normalized
        5126 => 16, // FLOAT
        ct => return Err(GlbError::UnsupportedFormat(format!("WEIGHTS_0 componentType {ct}"))),
    };
    let (data, count, stride, ct) = accessor_slice(doc, bin, acc_idx, "VEC4", elem_bytes)?;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let b = &data[i * stride..];
        let mut w = match ct {
            5121 => [
                b[0] as f32 / 255.0,
                b[1] as f32 / 255.0,
                b[2] as f32 / 255.0,
                b[3] as f32 / 255.0,
            ],
            5123 => [
                u16::from_le_bytes(b[0..2].try_into().unwrap()) as f32 / 65535.0,
                u16::from_le_bytes(b[2..4].try_into().unwrap()) as f32 / 65535.0,
                u16::from_le_bytes(b[4..6].try_into().unwrap()) as f32 / 65535.0,
                u16::from_le_bytes(b[6..8].try_into().unwrap()) as f32 / 65535.0,
            ],
            5126 => [
                read_f32(&b[0..]),
                read_f32(&b[4..]),
                read_f32(&b[8..]),
                read_f32(&b[12..]),
            ],
            _ => unreachable!(),
        };
        let sum = w[0] + w[1] + w[2] + w[3];
        if sum > 1e-6 {
            for v in &mut w {
                *v /= sum;
            }
        } else {
            w = [1.0, 0.0, 0.0, 0.0];
        }
        out.push(w);
    }
    Ok(out)
}
