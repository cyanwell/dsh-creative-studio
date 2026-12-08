//! 3D Skeletal Hierarchy, LBS & Dual-Quaternion Skinning, and VRM-style SpringBone Physics.
//!
//! Supports:
//! - Hierarchical forward kinematics (FK) from glTF node trees
//! - Linear Blend Skinning (LBS) and Dual-Quaternion Skinning (DQS)
//! - VRM-style SpringBone Verlet chains with sphere & capsule colliders for
//!   cat ears, back hair, and 3-segment tails
//! - Procedural breathing & secondary motion driver

use crate::glb::{GlbAsset, MeshPrimitive, Node};
use crate::math::{DualQuat, Mat4, Quat, Vec3};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkinningMode {
    /// Standard Linear Blend Skinning (4x4 weighted matrix sum).
    LinearBlend,
    /// Dual-Quaternion Skinning (volume-preserving twist without candy-wrapper collapse).
    DualQuaternion,
}

#[derive(Debug, Clone)]
pub enum SpringCollider {
    Sphere {
        node_index: usize,
        offset: Vec3,
        radius: f32,
    },
    Capsule {
        node_index: usize,
        start: Vec3,
        end: Vec3,
        radius: f32,
    },
}

#[derive(Debug, Clone)]
pub struct SpringBoneJoint {
    pub node_index: usize,
    pub parent_index: usize,
    pub bone_axis_local: Vec3,
    pub bone_length: f32,
    pub stiffness: f32,
    pub drag: f32,
    pub gravity_power: f32,
    pub gravity_dir: Vec3,
    pub hit_radius: f32,
    // Verlet integration state (world space tail tip position)
    current_tail: Vec3,
    prev_tail: Vec3,
    initialized: bool,
}

impl SpringBoneJoint {
    pub fn new(
        node_index: usize,
        parent_index: usize,
        bone_axis_local: Vec3,
        bone_length: f32,
        stiffness: f32,
        drag: f32,
        gravity_power: f32,
        hit_radius: f32,
    ) -> Self {
        Self {
            node_index,
            parent_index,
            bone_axis_local: bone_axis_local.normalize_or(Vec3::new(0.0, -1.0, 0.0)),
            bone_length: bone_length.max(0.01),
            stiffness: stiffness.clamp(0.0, 4.0),
            drag: drag.clamp(0.0, 0.99),
            gravity_power,
            gravity_dir: Vec3::new(0.0, -1.0, 0.0),
            hit_radius: hit_radius.max(0.005),
            current_tail: Vec3::ZERO,
            prev_tail: Vec3::ZERO,
            initialized: false,
        }
    }

    pub fn current_tail_world(&self) -> Vec3 {
        self.current_tail
    }
}

/// Live articulated pose state for a glTF skeleton + SpringBone simulation.
#[derive(Debug, Clone)]
pub struct SkeletonPose {
    pub rest_nodes: Vec<Node>,
    pub local_rotations: Vec<Quat>,
    pub local_translations: Vec<Vec3>,
    pub world_matrices: Vec<Mat4>,
    pub spring_joints: Vec<SpringBoneJoint>,
    pub colliders: Vec<SpringCollider>,
}

impl SkeletonPose {
    pub fn from_asset(asset: &GlbAsset) -> Self {
        let local_rotations = asset.nodes.iter().map(|n| n.rotation).collect();
        let local_translations = asset.nodes.iter().map(|n| n.translation).collect();
        let mut pose = Self {
            rest_nodes: asset.nodes.clone(),
            local_rotations,
            local_translations,
            world_matrices: vec![Mat4::IDENTITY; asset.nodes.len()],
            spring_joints: Vec::new(),
            colliders: Vec::new(),
        };
        pose.update_world_matrices();
        pose.auto_configure_anime_spring_bones();
        pose
    }

    pub fn find_node(&self, name: &str) -> Option<usize> {
        self.rest_nodes.iter().position(|n| n.name == name)
    }

    pub fn reset_to_bind(&mut self) {
        for (i, n) in self.rest_nodes.iter().enumerate() {
            self.local_rotations[i] = n.rotation;
            self.local_translations[i] = n.translation;
        }
        self.update_world_matrices();
    }

    /// Automatically attach VRM-style SpringBone chains and body colliders when
    /// standard anime catgirl bones (`Ear_L`, `Ear_R`, `Hair_Back_*`, `Tail_*`) exist.
    pub fn auto_configure_anime_spring_bones(&mut self) {
        self.spring_joints.clear();
        self.colliders.clear();

        // Add sphere/capsule colliders on Head & Torso to prevent hair/tail interpenetration
        if let Some(head) = self.find_node("Head") {
            self.colliders.push(SpringCollider::Sphere {
                node_index: head,
                offset: Vec3::new(0.0, 0.03, 0.0),
                radius: 0.11,
            });
        }
        if let Some(hips) = self.find_node("Hips") {
            self.colliders.push(SpringCollider::Capsule {
                node_index: hips,
                start: Vec3::new(0.0, -0.05, 0.0),
                end: Vec3::new(0.0, 0.28, 0.0),
                radius: 0.12,
            });
        }

        // Cat ears (stiff, bouncy upward springs)
        for &(name, axis) in &[
            ("Ear_L", Vec3::new(0.25, 1.0, 0.0)),
            ("Ear_R", Vec3::new(-0.25, 1.0, 0.0)),
        ] {
            if let Some(idx) = self.find_node(name) {
                if let Some(parent) = self.rest_nodes[idx].parent {
                    self.spring_joints.push(SpringBoneJoint::new(
                        idx, parent, axis, 0.09, 1.8, 0.35, 0.05, 0.02,
                    ));
                }
            }
        }

        // Long back hair chain
        for &(name, stiffness, drag) in &[
            ("Hair_Back_1", 0.9, 0.35),
            ("Hair_Back_2", 0.65, 0.30),
        ] {
            if let Some(idx) = self.find_node(name) {
                if let Some(parent) = self.rest_nodes[idx].parent {
                    self.spring_joints.push(SpringBoneJoint::new(
                        idx, parent, Vec3::new(0.0, -1.0, -0.15), 0.18, stiffness, drag, 0.35, 0.04,
                    ));
                }
            }
        }

        // 3-segment fluffy cat tail chain
        for &(name, stiffness, drag) in &[
            ("Tail_1", 1.1, 0.30),
            ("Tail_2", 0.85, 0.28),
            ("Tail_3", 0.65, 0.25),
        ] {
            if let Some(idx) = self.find_node(name) {
                if let Some(parent) = self.rest_nodes[idx].parent {
                    self.spring_joints.push(SpringBoneJoint::new(
                        idx, parent, Vec3::new(0.35, -0.75, -0.55), 0.17, stiffness, drag, 0.22, 0.05,
                    ));
                }
            }
        }

        // Initialize Verlet tail positions in bind pose
        self.initialize_spring_tails();
    }

    fn initialize_spring_tails(&mut self) {
        self.update_world_matrices();
        for sj in &mut self.spring_joints {
            let wm = self.world_matrices[sj.node_index];
            let head = wm.translation();
            let dir = wm.transform_vector(sj.bone_axis_local).normalize_or(Vec3::new(0.0, -1.0, 0.0));
            let tail = head + dir * sj.bone_length;
            sj.current_tail = tail;
            sj.prev_tail = tail;
            sj.initialized = true;
        }
    }

    /// Recompute world transform matrices for all nodes via top-down FK.
    pub fn update_world_matrices(&mut self) {
        let n = self.rest_nodes.len();
        let mut computed = vec![false; n];
        for i in 0..n {
            self.compute_node_world(i, &mut computed);
        }
    }

    fn compute_node_world(&mut self, idx: usize, computed: &mut [bool]) {
        if computed[idx] {
            return;
        }
        let local = if let Some(m) = self.rest_nodes[idx].matrix {
            m
        } else {
            Mat4::from_trs(
                self.local_translations[idx],
                self.local_rotations[idx],
                self.rest_nodes[idx].scale,
            )
        };
        if let Some(parent) = self.rest_nodes[idx].parent {
            self.compute_node_world(parent, computed);
            self.world_matrices[idx] = self.world_matrices[parent].mul_mat4(&local);
        } else {
            self.world_matrices[idx] = local;
        }
        computed[idx] = true;
    }

    /// Apply subtle stylized anime idle motion (breathing chest rise, gentle head tilt,
    /// tail sway impulse) and step VRM SpringBone Verlet physics + colliders.
    pub fn step_procedural_animation(&mut self, time_sec: f32, dt: f32) {
        let dt = dt.clamp(1.0 / 240.0, 1.0 / 20.0);

        // Reset kinematic base bones to bind before applying procedural offsets
        for (i, n) in self.rest_nodes.iter().enumerate() {
            self.local_rotations[i] = n.rotation;
            self.local_translations[i] = n.translation;
        }

        // Gentle breathing wave
        let breath = (time_sec * 2.1).sin();
        if let Some(chest) = self.find_node("Chest") {
            self.local_rotations[chest] =
                self.rest_nodes[chest].rotation * Quat::from_euler_xyz(breath * 0.022, 0.0, 0.0);
        }
        if let Some(head) = self.find_node("Head") {
            let nod = (time_sec * 1.4).sin() * 0.025;
            let tilt = (time_sec * 0.95).cos() * 0.032;
            self.local_rotations[head] =
                self.rest_nodes[head].rotation * Quat::from_euler_xyz(nod, 0.0, tilt);
        }

        // Gentle cat-tail wave root impulse (feeds naturally into SpringBone chain!)
        if let Some(t1) = self.find_node("Tail_1") {
            let sway = (time_sec * 2.6).sin() * 0.14;
            let lift = (time_sec * 1.3).cos() * 0.06;
            self.local_rotations[t1] =
                self.rest_nodes[t1].rotation * Quat::from_euler_xyz(lift, sway, sway * 0.35);
        }

        self.update_world_matrices();

        // Step SpringBone Verlet physics + sphere/capsule collision push-out
        let external_wind = Vec3::new((time_sec * 1.9).sin() * 0.28, 0.0, (time_sec * 1.3).cos() * 0.18);
        self.step_spring_bones(dt, external_wind);
    }

    /// Step all VRM SpringBone Verlet chains with sphere & capsule collider resolution.
    pub fn step_spring_bones(&mut self, dt: f32, external_force: Vec3) {
        let colliders = self.colliders.clone();

        for i in 0..self.spring_joints.len() {
            let node_idx = self.spring_joints[i].node_index;
            let parent_idx = self.spring_joints[i].parent_index;

            let parent_world = self.world_matrices[parent_idx];
            let head_world = parent_world.transform_point(self.local_translations[node_idx]);
            let rest_rot_world = Quat::from_mat4(&parent_world) * self.local_rotations[node_idx];

            let bone_axis = self.spring_joints[i].bone_axis_local;
            let bone_len = self.spring_joints[i].bone_length;
            let rest_dir_world = rest_rot_world.rotate_vec3(bone_axis).normalize_or(Vec3::new(0.0, -1.0, 0.0));

            if !self.spring_joints[i].initialized {
                let t = head_world + rest_dir_world * bone_len;
                self.spring_joints[i].current_tail = t;
                self.spring_joints[i].prev_tail = t;
                self.spring_joints[i].initialized = true;
            }

            let cur = self.spring_joints[i].current_tail;
            let prev = self.spring_joints[i].prev_tail;
            let drag = self.spring_joints[i].drag;
            let stiffness = self.spring_joints[i].stiffness;
            let gravity = self.spring_joints[i].gravity_dir * self.spring_joints[i].gravity_power;
            let hit_radius = self.spring_joints[i].hit_radius;

            // Verlet integration: inertia + spring pull toward rest pose + gravity + wind
            let inertia = (cur - prev) * (1.0 - drag);
            let stiffness_force = rest_dir_world * (stiffness * dt);
            let ext_disp = (gravity + external_force) * (dt * dt);
            let mut next_tail = cur + inertia + stiffness_force + ext_disp;

            // Enforce constant bone length
            next_tail = head_world + (next_tail - head_world).normalize_or(rest_dir_world) * bone_len;

            // Resolve against sphere & capsule colliders
            for col in &colliders {
                match *col {
                    SpringCollider::Sphere {
                        node_index: c_node,
                        offset,
                        radius,
                    } => {
                        let center = self.world_matrices[c_node].transform_point(offset);
                        let min_d = radius + hit_radius;
                        let diff = next_tail - center;
                        let dist = diff.length();
                        if dist < min_d && dist > 1e-6 {
                            next_tail = center + diff * (min_d / dist);
                            next_tail = head_world
                                + (next_tail - head_world).normalize_or(rest_dir_world) * bone_len;
                        }
                    }
                    SpringCollider::Capsule {
                        node_index: c_node,
                        start,
                        end,
                        radius,
                    } => {
                        let wm = self.world_matrices[c_node];
                        let a = wm.transform_point(start);
                        let b = wm.transform_point(end);
                        let ab = b - a;
                        let ab_len2 = ab.length_sq().max(1e-8);
                        let t = ((next_tail - a).dot(ab) / ab_len2).clamp(0.0, 1.0);
                        let closest = a + ab * t;
                        let min_d = radius + hit_radius;
                        let diff = next_tail - closest;
                        let dist = diff.length();
                        if dist < min_d && dist > 1e-6 {
                            next_tail = closest + diff * (min_d / dist);
                            next_tail = head_world
                                + (next_tail - head_world).normalize_or(rest_dir_world) * bone_len;
                        }
                    }
                }
            }

            self.spring_joints[i].prev_tail = cur;
            self.spring_joints[i].current_tail = next_tail;

            // Convert solved world tail direction back into local node rotation delta
            let new_dir_world = (next_tail - head_world).normalize_or(rest_dir_world);
            let delta_world = Quat::from_rotation_arc(rest_dir_world, new_dir_world);
            let parent_rot = Quat::from_mat4(&parent_world);
            let new_world_rot = (delta_world * rest_rot_world).normalize();
            let new_local_rot = (parent_rot.conjugate() * new_world_rot).normalize();

            self.local_rotations[node_idx] = new_local_rot;
            self.update_world_matrices();
        }
    }

    /// Compute joint skinning matrices (`world_matrix[joint] * inverse_bind_matrix[i]`).
    pub fn compute_skin_matrices(&self, asset: &GlbAsset, skin_index: usize) -> Vec<Mat4> {
        let Some(skin) = asset.skins.get(skin_index) else {
            return vec![Mat4::IDENTITY];
        };
        skin.joints
            .iter()
            .zip(skin.inverse_bind_matrices.iter())
            .map(|(&node_idx, ibm)| self.world_matrices[node_idx].mul_mat4(ibm))
            .collect()
    }
}

/// Deform a mesh primitive into posed positions and normals using LBS or Dual-Quaternion Skinning.
pub fn skin_primitive(
    primitive: &MeshPrimitive,
    skin_matrices: &[Mat4],
    mode: SkinningMode,
) -> (Vec<Vec3>, Vec<Vec3>) {
    let n = primitive.positions.len();
    if skin_matrices.is_empty() {
        return (primitive.positions.clone(), primitive.normals.clone());
    }

    let mut out_pos = Vec::with_capacity(n);
    let mut out_nrm = Vec::with_capacity(n);
    let max_j = skin_matrices.len() - 1;

    match mode {
        SkinningMode::LinearBlend => {
            for i in 0..n {
                let p = primitive.positions[i];
                let nrm = primitive.normals[i];
                let js = primitive.joints[i];
                let ws = primitive.weights[i];

                let mut sp = Vec3::ZERO;
                let mut sn = Vec3::ZERO;
                for k in 0..4 {
                    let w = ws[k];
                    if w <= 1e-7 {
                        continue;
                    }
                    let m = &skin_matrices[(js[k] as usize).min(max_j)];
                    sp += m.transform_point(p) * w;
                    sn += m.transform_vector(nrm) * w;
                }
                out_pos.push(sp);
                out_nrm.push(sn.normalize_or(nrm));
            }
        }
        SkinningMode::DualQuaternion => {
            let dqs: Vec<DualQuat> = skin_matrices.iter().map(DualQuat::from_mat4).collect();
            for i in 0..n {
                let p = primitive.positions[i];
                let nrm = primitive.normals[i];
                let js = primitive.joints[i];
                let ws = primitive.weights[i];

                let q4 = [
                    dqs[(js[0] as usize).min(max_j)],
                    dqs[(js[1] as usize).min(max_j)],
                    dqs[(js[2] as usize).min(max_j)],
                    dqs[(js[3] as usize).min(max_j)],
                ];
                let blended = DualQuat::blend(&q4, ws);
                out_pos.push(blended.transform_point(p));
                out_nrm.push(blended.transform_normal(nrm));
            }
        }
    }

    (out_pos, out_nrm)
}
