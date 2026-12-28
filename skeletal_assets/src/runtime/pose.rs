//! Runtime pose data: index-based local-space bone transforms, curves and root
//! motion, with the blend, additive and space-conversion operations every
//! graph node is built from.
//!
//! Everything here is deterministic: no hash-map iteration order reaches a
//! result (curves are ordered maps) and all math is plain `f32`.

use std::collections::BTreeMap;
use std::sync::Arc;

use glam::{Mat4, Quat, Vec3, Vec4};

use crate::math::Transform;
use crate::skeleton::Skeleton;

/// The mesh-space matrix of a bone a physics body owns: `placed` (the body's,
/// which places and turns the bone and carries no scale) with the scale the
/// bone has in `held`, the pose under it (an armature root may set one).
pub fn keep_scale(placed: Mat4, held: Mat4) -> Mat4 {
    let (scale, _, _) = held.to_scale_rotation_translation();
    placed * Mat4::from_scale(scale)
}

/// Translation, rotation and scale of one bone relative to its parent.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BoneTransform {
    pub translation: Vec3,
    pub rotation: Quat,
    pub scale: Vec3,
}

impl BoneTransform {
    pub const IDENTITY: Self = Self {
        translation: Vec3::ZERO,
        rotation: Quat::IDENTITY,
        scale: Vec3::ONE,
    };

    pub fn new(translation: Vec3, rotation: Quat, scale: Vec3) -> Self {
        Self {
            translation,
            rotation,
            scale,
        }
    }

    /// From the asset format's Euler-angle transform, through its matrix so the
    /// rotation convention is exactly the one the editor preview uses.
    pub fn from_asset(transform: &Transform) -> Self {
        Self::from_mat4(Mat4::from_cols_array(&transform.to_matrix().0))
    }

    pub fn from_mat4(matrix: Mat4) -> Self {
        let (scale, rotation, translation) = matrix.to_scale_rotation_translation();
        Self {
            translation,
            rotation: rotation.normalize(),
            scale,
        }
    }

    pub fn to_mat4(&self) -> Mat4 {
        Mat4::from_scale_rotation_translation(self.scale, self.rotation, self.translation)
    }

    /// Its matrix under a parent's that places, turns and scales (a bone's in
    /// mesh space): `parent * self.to_mat4()`, without the work for the last
    /// row of each, which says nothing.
    fn under(&self, parent: &Mat4) -> Mat4 {
        let (x, y, z) = (parent.x_axis, parent.y_axis, parent.z_axis);
        let turned = |v: Vec3| x * v.x + y * v.y + z * v.z;
        let q = self.rotation;
        let (x2, y2, z2) = (q.x + q.x, q.y + q.y, q.z + q.z);
        let (xx, xy, xz) = (q.x * x2, q.x * y2, q.x * z2);
        let (yy, yz, zz) = (q.y * y2, q.y * z2, q.z * z2);
        let (wx, wy, wz) = (q.w * x2, q.w * y2, q.w * z2);
        Mat4::from_cols(
            turned(Vec3::new(1.0 - (yy + zz), xy + wz, xz - wy) * self.scale.x),
            turned(Vec3::new(xy - wz, 1.0 - (xx + zz), yz + wx) * self.scale.y),
            turned(Vec3::new(xz + wy, yz - wx, 1.0 - (xx + yy)) * self.scale.z),
            turned(self.translation) + parent.w_axis,
        )
    }

    /// Interpolates toward `other`: lerp for translation and scale, shortest-arc
    /// slerp for rotation. `w` is not clamped.
    pub fn blend(&self, other: &Self, w: f32) -> Self {
        Self {
            translation: self.translation.lerp(other.translation, w),
            rotation: slerp_short(self.rotation, other.rotation, w),
            scale: self.scale.lerp(other.scale, w),
        }
    }

    pub fn is_finite(&self) -> bool {
        self.translation.is_finite() && self.rotation.is_finite() && self.scale.is_finite()
    }
}

impl Default for BoneTransform {
    fn default() -> Self {
        Self::IDENTITY
    }
}

/// Shortest-arc spherical interpolation that never produces NaN for
/// near-identical or opposite inputs.
pub fn slerp_short(a: Quat, b: Quat, w: f32) -> Quat {
    let alike = a.dot(b);
    let b = if alike < 0.0 { -b } else { b };
    let q = if alike.abs() > 0.9995 {
        a + (b - a) * w
    } else {
        a.slerp(b, w)
    };
    let q = q.normalize();
    if q.is_finite() {
        q
    } else {
        a
    }
}

/// Root motion over one update: a rigid delta in the actor's space, composed on
/// the right (`object_next = object * delta`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RootMotion {
    pub translation: Vec3,
    pub rotation: Quat,
}

impl RootMotion {
    pub const IDENTITY: Self = Self {
        translation: Vec3::ZERO,
        rotation: Quat::IDENTITY,
    };

    pub fn is_identity(&self) -> bool {
        self.translation == Vec3::ZERO && self.rotation == Quat::IDENTITY
    }

    pub fn to_mat4(&self) -> Mat4 {
        Mat4::from_rotation_translation(self.rotation, self.translation)
    }

    pub fn from_mat4(m: Mat4) -> Self {
        let (_, rotation, translation) = m.to_scale_rotation_translation();
        Self {
            translation,
            rotation: rotation.normalize(),
        }
    }

    /// `self` then `next`.
    pub fn then(&self, next: &Self) -> Self {
        Self {
            translation: self.translation + self.rotation * next.translation,
            rotation: (self.rotation * next.rotation).normalize(),
        }
    }

    pub fn inverse(&self) -> Self {
        let r = self.rotation.inverse();
        Self {
            translation: r * -self.translation,
            rotation: r,
        }
    }

    pub fn blend(&self, other: &Self, w: f32) -> Self {
        Self {
            translation: self.translation.lerp(other.translation, w),
            rotation: slerp_short(self.rotation, other.rotation, w),
        }
    }

    /// Scaled by `w` toward the identity.
    pub fn scaled(&self, w: f32) -> Self {
        Self::IDENTITY.blend(self, w)
    }
}

impl Default for RootMotion {
    fn default() -> Self {
        Self::IDENTITY
    }
}

/// Named scalar channels carried with a pose.
pub type Curves = BTreeMap<String, f32>;

/// Blend two curve sets; an absent curve counts as 0.
pub fn blend_curves(a: &Curves, b: &Curves, w: f32) -> Curves {
    let mut out = Curves::new();
    for (name, &va) in a {
        out.insert(
            name.clone(),
            va + (b.get(name).copied().unwrap_or(0.0) - va) * w,
        );
    }
    for (name, &vb) in b {
        out.entry(name.clone()).or_insert(vb * w);
    }
    out
}

/// What a pose's bone transforms mean.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PoseKind {
    /// A complete local-space pose.
    Full,
    /// A difference applied in each bone's parent-local frame.
    AdditiveLocal,
    /// A difference applied in mesh space.
    AdditiveMesh,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Pose {
    pub bones: Vec<BoneTransform>,
    pub curves: Curves,
    pub root_motion: RootMotion,
    /// The part of `root_motion` that came from Montages playing in `Montage` root-motion mode.
    pub montage_root_motion: RootMotion,
    pub kind: PoseKind,
}

impl Pose {
    pub fn from_bones(bones: Vec<BoneTransform>) -> Self {
        Self {
            bones,
            curves: Curves::new(),
            root_motion: RootMotion::IDENTITY,
            montage_root_motion: RootMotion::IDENTITY,
            kind: PoseKind::Full,
        }
    }

    pub fn blend(&self, other: &Self, w: f32) -> Self {
        let mut out = self.clone();
        out.blend_to(other, w);
        out
    }

    /// Go `w` of the way to `other`.
    pub fn blend_to(&mut self, other: &Self, w: f32) {
        debug_assert_eq!(self.bones.len(), other.bones.len());
        for (bone, other) in self.bones.iter_mut().zip(&other.bones) {
            *bone = bone.blend(other, w);
        }
        if !self.curves.is_empty() || !other.curves.is_empty() {
            self.curves = blend_curves(&self.curves, &other.curves, w);
        }
        let montage = &mut self.montage_root_motion;
        *montage = montage.blend(&other.montage_root_motion, w);
        self.root_motion = self.root_motion.blend(&other.root_motion, w);
    }

    pub fn is_finite(&self) -> bool {
        // Nothing times what is finite is nothing, and not a number otherwise.
        let sum = self.bones.iter().fold(Vec4::ZERO, |sum, bone| {
            let (at, scale) = (bone.translation, bone.scale);
            let (at, scale) = (at.extend(scale.x), scale.extend(0.0));
            sum + (Vec4::from(bone.rotation) * 0.0 + at * 0.0 + scale * 0.0)
        });
        sum == Vec4::ZERO
    }
}

/// Weighted blend of several poses: weights are normalised to sum to 1 (all
/// zero selects the first), then poses blend pairwise in order, so the result
/// does not depend on anything but the input order. One that is alone is
/// handed on as it is.
pub fn blend_weighted(poses: Vec<(Arc<Pose>, f32)>) -> Option<Arc<Pose>> {
    if !poses.iter().any(|(_, w)| *w > 0.0) {
        return poses.into_iter().next().map(|(pose, _)| pose);
    }
    let mut counting = poses.into_iter().filter(|(_, w)| *w > 0.0);
    let (mut blended, mut total) = counting.next()?;
    for (pose, w) in counting {
        total += w;
        Arc::make_mut(&mut blended).blend_to(&pose, w / total);
    }
    Some(blended)
}

/// Index-based skeleton: parents precede children in `order`.
#[derive(Clone, Debug)]
pub struct RuntimeSkeleton {
    pub id: String,
    pub ids: Vec<String>,
    pub names: Vec<String>,
    pub parents: Vec<Option<usize>>,
    /// Topological order, parents first, ties by asset order.
    pub order: Vec<usize>,
    pub bind: Vec<BoneTransform>,
    /// Named bone masks of the skeleton asset, for `BoneMaskSpec::named` references.
    pub mask_library: Vec<crate::bone_mask::NamedBoneMask>,
    index: std::collections::HashMap<String, usize>,
    name_index: std::collections::HashMap<String, usize>,
}

impl RuntimeSkeleton {
    pub fn new(id: impl Into<String>, skeleton: &Skeleton) -> Result<Self, String> {
        skeleton
            .validate()
            .map_err(|e| format!("skeleton hierarchy is invalid: {e}"))?;
        let ids: Vec<String> = skeleton.bones.iter().map(|b| b.id.clone()).collect();
        let index: std::collections::HashMap<String, usize> = ids
            .iter()
            .cloned()
            .enumerate()
            .map(|(i, id)| (id, i))
            .collect();
        let parents: Vec<Option<usize>> = skeleton
            .bones
            .iter()
            .map(|b| b.parent.as_ref().and_then(|p| index.get(p).copied()))
            .collect();
        let mut order = Vec::with_capacity(ids.len());
        let mut placed = vec![false; ids.len()];
        while order.len() < ids.len() {
            let before = order.len();
            for i in 0..ids.len() {
                if !placed[i] && parents[i].is_none_or(|p| placed[p]) {
                    placed[i] = true;
                    order.push(i);
                }
            }
            if order.len() == before {
                return Err("skeleton hierarchy has a cycle".into());
            }
        }
        let names: Vec<String> = skeleton.bones.iter().map(|b| b.name.clone()).collect();
        let name_index = names
            .iter()
            .cloned()
            .enumerate()
            .map(|(i, n)| (n, i))
            .collect();
        Ok(Self {
            id: id.into(),
            names,
            bind: skeleton
                .bones
                .iter()
                .map(|b| BoneTransform::from_asset(&b.bind_transform))
                .collect(),
            ids,
            parents,
            order,
            mask_library: Vec::new(),
            index,
            name_index,
        })
    }

    /// This skeleton with the asset's named masks attached.
    pub fn with_mask_library(mut self, masks: Vec<crate::bone_mask::NamedBoneMask>) -> Self {
        self.mask_library = masks;
        self
    }

    pub fn len(&self) -> usize {
        self.ids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    /// A bone by stable id.
    pub fn bone(&self, id: &str) -> Option<usize> {
        self.index.get(id).copied()
    }

    /// A bone by stable id, falling back to its display name.
    pub fn bone_by_id_or_name(&self, key: &str) -> Option<usize> {
        self.bone(key).or_else(|| self.name_index.get(key).copied())
    }

    pub fn bind_pose(&self) -> Pose {
        Pose::from_bones(self.bind.clone())
    }

    pub fn depth(&self, bone: usize) -> usize {
        let mut d = 0;
        let mut at = self.parents[bone];
        while let Some(p) = at {
            d += 1;
            at = self.parents[p];
        }
        d
    }

    /// Whether `ancestor` is `bone` or one of its ancestors.
    pub fn is_ancestor_or_self(&self, ancestor: usize, bone: usize) -> bool {
        let mut at = Some(bone);
        while let Some(b) = at {
            if b == ancestor {
                return true;
            }
            at = self.parents[b];
        }
        false
    }

    /// Bones from `start` down to `end`, or `None` if `end` is not below `start`.
    pub fn chain(&self, start: usize, end: usize) -> Option<Vec<usize>> {
        let mut out = vec![end];
        let mut at = end;
        while at != start {
            at = self.parents[at]?;
            out.push(at);
        }
        out.reverse();
        Some(out)
    }

    pub fn children(&self, bone: usize) -> impl Iterator<Item = usize> + '_ {
        (0..self.len()).filter(move |&i| self.parents[i] == Some(bone))
    }

    /// Mesh-space matrices of every bone for a local pose.
    pub fn to_mesh_space(&self, local: &[BoneTransform]) -> Vec<Mat4> {
        let mut out = vec![Mat4::IDENTITY; self.len()];
        self.place(local, &mut out, |m| *m, |m| m);
        out
    }

    /// [`Self::to_mesh_space`] as those who show a pose share it, written once.
    pub fn to_shown_pose(&self, local: &[BoneTransform]) -> Arc<[[[f32; 4]; 4]]> {
        let nothing = std::iter::repeat_n(Default::default(), self.len());
        let mut out: Arc<[[[f32; 4]; 4]]> = nothing.collect();
        let bones = Arc::get_mut(&mut out).expect("nobody else has it yet");
        self.place(local, bones, Mat4::from_cols_array_2d, |m| {
            m.to_cols_array_2d()
        });
        out
    }

    fn place<M>(
        &self,
        local: &[BoneTransform],
        out: &mut [M],
        read: impl Fn(&M) -> Mat4,
        write: impl Fn(Mat4) -> M,
    ) {
        for &i in &self.order {
            out[i] = write(match self.parents[i] {
                Some(p) => local[i].under(&read(&out[p])),
                None => local[i].to_mat4(),
            });
        }
    }

    /// Mesh-space transforms where some bones are owned by something else (a
    /// physics body): an overridden bone takes its given mesh-space matrix and
    /// every other bone keeps its animated local transform, so descendants of an
    /// overridden bone follow it unless they are overridden themselves.
    pub fn to_mesh_space_with_overrides(
        &self,
        local: &[BoneTransform],
        overrides: &[(usize, Mat4)],
    ) -> Vec<Mat4> {
        let mut owned: Vec<Option<Mat4>> = vec![None; self.len()];
        for &(bone, matrix) in overrides {
            if let Some(slot) = owned.get_mut(bone) {
                *slot = Some(matrix);
            }
        }
        let mut out = vec![Mat4::IDENTITY; self.len()];
        for &i in &self.order {
            out[i] = match (owned[i], self.parents[i]) {
                (Some(m), _) => m,
                (None, Some(p)) => out[p] * local[i].to_mat4(),
                (None, None) => local[i].to_mat4(),
            };
        }
        out
    }

    /// Local transforms that produce `mesh` (the inverse of [`Self::to_mesh_space`]).
    pub fn from_mesh_space(&self, mesh: &[Mat4]) -> Vec<BoneTransform> {
        let mut out = vec![BoneTransform::IDENTITY; self.len()];
        for &i in &self.order {
            let local = match self.parents[i] {
                Some(p) => mesh[p].inverse() * mesh[i],
                None => mesh[i],
            };
            out[i] = BoneTransform::from_mat4(local);
        }
        out
    }

    /// Mesh-space matrix of one bone, composed along its ancestors only.
    pub fn bone_mesh_space(&self, local: &[BoneTransform], bone: usize) -> Mat4 {
        let mut chain = vec![bone];
        let mut at = bone;
        while let Some(p) = self.parents[at] {
            chain.push(p);
            at = p;
        }
        chain
            .iter()
            .rev()
            .fold(Mat4::IDENTITY, |acc, &b| acc * local[b].to_mat4())
    }

    /// Skinning-ready bone transforms: `mesh_space * inverse_bind`, using the
    /// skeleton's bind pose as the reference.
    pub fn inverse_bind(&self) -> Vec<Mat4> {
        self.to_mesh_space(&self.bind)
            .into_iter()
            .map(|m| m.inverse())
            .collect()
    }
}

/// Make an additive pose: `source` relative to `reference`.
pub fn make_additive(
    skel: &RuntimeSkeleton,
    source: &Pose,
    reference: &Pose,
    mesh_space: bool,
) -> Pose {
    let mut curves = Curves::new();
    for (name, &v) in &source.curves {
        curves.insert(
            name.clone(),
            v - reference.curves.get(name).copied().unwrap_or(0.0),
        );
    }
    for (name, &v) in &reference.curves {
        curves.entry(name.clone()).or_insert(-v);
    }
    let bones = if mesh_space {
        let s = skel.to_mesh_space(&source.bones);
        let r = skel.to_mesh_space(&reference.bones);
        (0..skel.len())
            .map(|i| {
                let (ss, sr, st) = s[i].to_scale_rotation_translation();
                let (rs, rr, rt) = r[i].to_scale_rotation_translation();
                BoneTransform::new(st - rt, (sr * rr.inverse()).normalize(), safe_div(ss, rs))
            })
            .collect()
    } else {
        source
            .bones
            .iter()
            .zip(&reference.bones)
            .map(|(s, r)| {
                BoneTransform::new(
                    s.translation - r.translation,
                    (r.rotation.inverse() * s.rotation).normalize(),
                    safe_div(s.scale, r.scale),
                )
            })
            .collect()
    };
    Pose {
        bones,
        curves,
        root_motion: RootMotion::IDENTITY,
        montage_root_motion: RootMotion::IDENTITY,
        kind: if mesh_space {
            PoseKind::AdditiveMesh
        } else {
            PoseKind::AdditiveLocal
        },
    }
}

fn safe_div(a: Vec3, b: Vec3) -> Vec3 {
    Vec3::new(
        if b.x.abs() > 1e-8 { a.x / b.x } else { 1.0 },
        if b.y.abs() > 1e-8 { a.y / b.y } else { 1.0 },
        if b.z.abs() > 1e-8 { a.z / b.z } else { 1.0 },
    )
}

/// Apply `additive` onto `base` with strength `alpha`. Curves add scaled by
/// `alpha`; root motion keeps the base's.
pub fn apply_additive(skel: &RuntimeSkeleton, base: &Pose, additive: &Pose, alpha: f32) -> Pose {
    let alpha = alpha.clamp(0.0, 1.0);
    let scaled = |a: &BoneTransform| {
        BoneTransform::new(
            a.translation * alpha,
            slerp_short(Quat::IDENTITY, a.rotation, alpha),
            Vec3::ONE.lerp(a.scale, alpha),
        )
    };
    let mut curves = base.curves.clone();
    for (name, &v) in &additive.curves {
        *curves.entry(name.clone()).or_insert(0.0) += v * alpha;
    }
    let bones = match additive.kind {
        PoseKind::AdditiveMesh => {
            let mut mesh = skel.to_mesh_space(&base.bones);
            for (i, m) in mesh.iter_mut().enumerate() {
                let (s, r, t) = m.to_scale_rotation_translation();
                let a = scaled(&additive.bones[i]);
                *m = Mat4::from_scale_rotation_translation(
                    s * a.scale,
                    (a.rotation * r).normalize(),
                    t + a.translation,
                );
            }
            skel.from_mesh_space(&mesh)
        }
        _ => base
            .bones
            .iter()
            .zip(&additive.bones)
            .map(|(b, a)| {
                let a = scaled(a);
                BoneTransform::new(
                    b.translation + a.translation,
                    (b.rotation * a.rotation).normalize(),
                    b.scale * a.scale,
                )
            })
            .collect(),
    };
    Pose {
        bones,
        curves,
        root_motion: base.root_motion,
        montage_root_motion: base.montage_root_motion,
        kind: PoseKind::Full,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::math::Vec3 as AssetVec3;
    use crate::skeleton::Bone;

    pub(crate) fn chain_skeleton(n: usize) -> Skeleton {
        Skeleton {
            bones: (0..n)
                .map(|i| Bone {
                    id: format!("b{i}"),
                    name: format!("bone_{i}"),
                    parent: (i > 0).then(|| format!("b{}", i - 1)),
                    bind_transform: Transform {
                        translation: AssetVec3::new(0.0, if i == 0 { 0.0 } else { 1.0 }, 0.0),
                        ..Transform::IDENTITY
                    },
                })
                .collect(),
        }
    }

    #[test]
    fn mesh_space_round_trips() {
        let skel = RuntimeSkeleton::new("s", &chain_skeleton(4)).unwrap();
        let mut local = skel.bind.clone();
        local[1].rotation = Quat::from_rotation_z(0.4);
        local[2].rotation = Quat::from_rotation_x(-0.7);
        let mesh = skel.to_mesh_space(&local);
        let back = skel.from_mesh_space(&mesh);
        for (a, b) in local.iter().zip(&back) {
            assert!((a.translation - b.translation).length() < 1e-4);
            assert!(a.rotation.dot(b.rotation).abs() > 0.9999);
        }
    }

    #[test]
    fn additive_make_then_apply_reproduces_the_source() {
        let skel = RuntimeSkeleton::new("s", &chain_skeleton(3)).unwrap();
        let reference = skel.bind_pose();
        let mut source = skel.bind_pose();
        source.bones[1].rotation = Quat::from_rotation_y(0.5);
        source.bones[2].translation += Vec3::new(0.1, 0.0, 0.0);
        source.curves.insert("a".into(), 2.0);
        for mesh in [false, true] {
            let add = make_additive(&skel, &source, &reference, mesh);
            let out = apply_additive(&skel, &reference, &add, 1.0);
            for (a, b) in source.bones.iter().zip(&out.bones) {
                assert!(
                    (a.translation - b.translation).length() < 1e-4,
                    "mesh={mesh}"
                );
                assert!(a.rotation.dot(b.rotation).abs() > 0.9999, "mesh={mesh}");
            }
            assert!((out.curves["a"] - 2.0).abs() < 1e-6);
            let half = apply_additive(&skel, &reference, &add, 0.5);
            assert!(
                half.bones[2].translation.x > 0.04 && half.bones[2].translation.x < 0.06 || mesh
            );
        }
    }

    #[test]
    fn weighted_blend_normalises_and_is_order_stable() {
        let skel = RuntimeSkeleton::new("s", &chain_skeleton(2)).unwrap();
        let at = |x: f32| {
            let mut pose = skel.bind_pose();
            pose.bones[1].translation.x = x;
            Arc::new(pose)
        };
        let (a, b) = (at(0.0), at(4.0));
        let blend =
            |wa: f32, wb: f32| blend_weighted(vec![(a.clone(), wa), (b.clone(), wb)]).unwrap();
        let p = blend(3.0, 1.0);
        assert!((p.bones[1].translation.x - 1.0).abs() < 1e-5);
        assert_eq!(p, blend(3.0, 1.0));
        assert!(Arc::ptr_eq(&blend(0.0, 0.0), &a));
        assert!(Arc::ptr_eq(&blend(0.0, 0.5), &b));
        // Those it was made from are as they were.
        assert_eq!(a.bones[1].translation.x, 0.0);
    }

    #[test]
    fn a_pose_with_one_bad_number_is_not_finite() {
        let skel = RuntimeSkeleton::new("s", &chain_skeleton(3)).unwrap();
        assert!(skel.bind_pose().is_finite());
        type Spoil = fn(&mut BoneTransform);
        let spoil: [Spoil; 4] = [
            |b| b.translation.y = f32::NAN,
            |b| b.scale.x = f32::INFINITY,
            |b| b.scale.z = f32::NEG_INFINITY,
            |b| b.rotation.w = f32::NAN,
        ];
        for spoil in spoil {
            let mut pose = skel.bind_pose();
            spoil(&mut pose.bones[1]);
            assert!(!pose.is_finite());
        }
    }

    #[test]
    fn curves_blend_with_absent_as_zero() {
        let mut a = Curves::new();
        a.insert("x".into(), 1.0);
        let mut b = Curves::new();
        b.insert("y".into(), 1.0);
        let c = blend_curves(&a, &b, 0.25);
        assert!((c["x"] - 0.75).abs() < 1e-6 && (c["y"] - 0.25).abs() < 1e-6);
    }

    #[test]
    fn an_overridden_bone_takes_its_matrix_and_its_children_follow_it() {
        let skel = RuntimeSkeleton::new("s", &chain_skeleton(4)).unwrap();
        let pose = skel.bind_pose();
        let plain = skel.to_mesh_space(&pose.bones);
        assert_eq!(
            skel.to_mesh_space_with_overrides(&pose.bones, &[]),
            plain,
            "no overrides: the animated pose"
        );
        // bone 1 is owned by a body that sits 5 up; bones 2 and 3 keep their local offsets under it
        let owned = Mat4::from_translation(Vec3::new(0.0, 5.0, 0.0));
        let out = skel.to_mesh_space_with_overrides(&pose.bones, &[(1, owned)]);
        assert_eq!(out[0], plain[0], "the parent is untouched");
        assert_eq!(out[1], owned);
        assert!(
            (out[2].w_axis.y - 6.0).abs() < 1e-5 && (out[3].w_axis.y - 7.0).abs() < 1e-5,
            "children follow: {:?} {:?}",
            out[2].w_axis,
            out[3].w_axis
        );
        // a descendant that is itself owned does not follow
        let both = skel.to_mesh_space_with_overrides(
            &pose.bones,
            &[
                (1, owned),
                (3, Mat4::from_translation(Vec3::new(9.0, 0.0, 0.0))),
            ],
        );
        assert!((both[2].w_axis.y - 6.0).abs() < 1e-5 && both[3].w_axis.x == 9.0);
        assert_eq!(
            skel.to_mesh_space_with_overrides(&pose.bones, &[(99, owned)]),
            plain,
            "unknown bones are ignored"
        );
    }

    #[test]
    fn a_bone_under_its_parent_is_the_product_of_their_matrices() {
        let turned = |x: f32, y: f32| Quat::from_rotation_x(x) * Quat::from_rotation_z(y);
        let parent = BoneTransform::new(
            Vec3::new(1.0, -2.0, 0.5),
            turned(0.7, -1.1),
            Vec3::new(1.0, 2.0, -0.5),
        );
        let bone = BoneTransform::new(
            Vec3::new(0.2, 0.9, -3.0),
            turned(-2.0, 0.4),
            Vec3::new(0.5, 1.5, 1.0),
        );
        let product = parent.to_mat4() * bone.to_mat4();
        assert!(bone.under(&parent.to_mat4()).abs_diff_eq(product, 1e-5));
    }

    #[test]
    fn the_shown_pose_is_the_pose_in_mesh_space() {
        let skel = RuntimeSkeleton::new("s", &chain_skeleton(4)).unwrap();
        let mesh = skel.to_mesh_space(&skel.bind);
        let mesh: Vec<_> = mesh.iter().map(|m| m.to_cols_array_2d()).collect();
        assert_eq!(skel.to_shown_pose(&skel.bind)[..], mesh[..]);
    }
}
