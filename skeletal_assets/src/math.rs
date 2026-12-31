//! Minimal 3D math: vectors and column-major 4x4 matrices.
//!
//! Only the operations needed to evaluate a skeletal pose and build a
//! camera view-projection matrix for the viewport renderer are implemented.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Vec3 {
    pub const ZERO: Vec3 = Vec3 {
        x: 0.0,
        y: 0.0,
        z: 0.0,
    };
    pub const ONE: Vec3 = Vec3 {
        x: 1.0,
        y: 1.0,
        z: 1.0,
    };

    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    pub fn lerp(self, other: Vec3, t: f32) -> Vec3 {
        Vec3::new(
            self.x + (other.x - self.x) * t,
            self.y + (other.y - self.y) * t,
            self.z + (other.z - self.z) * t,
        )
    }

    #[expect(
        clippy::should_implement_trait,
        reason = "called by name, like the others here"
    )]
    pub fn sub(self, other: Vec3) -> Vec3 {
        Vec3::new(self.x - other.x, self.y - other.y, self.z - other.z)
    }

    #[expect(
        clippy::should_implement_trait,
        reason = "called by name, like the others here"
    )]
    pub fn add(self, other: Vec3) -> Vec3 {
        Vec3::new(self.x + other.x, self.y + other.y, self.z + other.z)
    }

    pub fn scale(self, s: f32) -> Vec3 {
        Vec3::new(self.x * s, self.y * s, self.z * s)
    }

    pub fn cross(self, other: Vec3) -> Vec3 {
        Vec3::new(
            self.y * other.z - self.z * other.y,
            self.z * other.x - self.x * other.z,
            self.x * other.y - self.y * other.x,
        )
    }

    pub fn dot(self, other: Vec3) -> f32 {
        self.x * other.x + self.y * other.y + self.z * other.z
    }

    pub fn length(self) -> f32 {
        (self.x * self.x + self.y * self.y + self.z * self.z).sqrt()
    }

    pub fn normalize(self) -> Vec3 {
        let len = self.length();
        if len < 1e-8 {
            self
        } else {
            self.scale(1.0 / len)
        }
    }

    pub fn to_array(self) -> [f32; 3] {
        [self.x, self.y, self.z]
    }
}

/// Column-major 4x4 matrix, stored as 16 floats (matches WGSL `mat4x4<f32>` layout).
#[derive(Clone, Copy, Debug)]
pub struct Mat4(pub [f32; 16]);

impl Mat4 {
    pub const IDENTITY: Mat4 = Mat4([
        1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
    ]);

    pub fn approx_eq(&self, other: &Self, tolerance: f32) -> bool {
        self.0.iter().zip(other.0).all(|(a, b)| {
            a.is_finite()
                && b.is_finite()
                && (a - b).abs() <= tolerance * (1.0 + a.abs().max(b.abs()))
        })
    }

    /// compare affine bases relative to each original column, without a unit-scale floor.
    /// translation allows 2e-5 units near zero and 2e-5 relative error at larger coordinates.
    pub fn preserves_affine(&self, original: &Self) -> bool {
        const TOLERANCE: f64 = 2e-5;
        if !self.0.iter().chain(&original.0).all(|v| v.is_finite()) {
            return false;
        }
        for col in 0..3 {
            let norm = (0..3)
                .map(|r| (original.0[col * 4 + r] as f64).powi(2))
                .sum::<f64>()
                .sqrt();
            let error = (0..3)
                .map(|r| (self.0[col * 4 + r] as f64 - original.0[col * 4 + r] as f64).powi(2))
                .sum::<f64>()
                .sqrt();
            if error > TOLERANCE * norm {
                return false;
            }
        }
        (12..15).all(|i| {
            (self.0[i] as f64 - original.0[i] as f64).abs()
                <= TOLERANCE * (1.0 + (original.0[i] as f64).abs())
        }) && [3, 7, 11, 15]
            .into_iter()
            .all(|i| self.0[i] == original.0[i])
    }

    pub fn from_translation(t: Vec3) -> Mat4 {
        let mut m = Mat4::IDENTITY;
        m.0[12] = t.x;
        m.0[13] = t.y;
        m.0[14] = t.z;
        m
    }

    pub fn from_scale(s: Vec3) -> Mat4 {
        let mut m = Mat4::IDENTITY;
        m.0[0] = s.x;
        m.0[5] = s.y;
        m.0[10] = s.z;
        m
    }

    /// Rotation matrix from XYZ Euler angles given in degrees, applied Z then Y then X.
    pub fn from_euler_xyz_deg(rot: Vec3) -> Mat4 {
        let (x, y, z) = (rot.x.to_radians(), rot.y.to_radians(), rot.z.to_radians());
        let (sx, cx) = (x.sin(), x.cos());
        let (sy, cy) = (y.sin(), y.cos());
        let (sz, cz) = (z.sin(), z.cos());

        // Rx * Ry * Rz
        Mat4([
            cy * cz,
            cy * sz,
            -sy,
            0.0,
            sx * sy * cz - cx * sz,
            sx * sy * sz + cx * cz,
            sx * cy,
            0.0,
            cx * sy * cz + sx * sz,
            cx * sy * sz - sx * cz,
            cx * cy,
            0.0,
            0.0,
            0.0,
            0.0,
            1.0,
        ])
    }

    /// Multiply two column-major matrices: `self * rhs`.
    pub fn mul(&self, rhs: &Mat4) -> Mat4 {
        let a = &self.0;
        let b = &rhs.0;
        let mut out = [0.0f32; 16];
        for col in 0..4 {
            for row in 0..4 {
                let mut sum = 0.0;
                for k in 0..4 {
                    sum += a[k * 4 + row] * b[col * 4 + k];
                }
                out[col * 4 + row] = sum;
            }
        }
        Mat4(out)
    }

    pub fn transform_point(&self, p: Vec3) -> Vec3 {
        let m = &self.0;
        Vec3::new(
            m[0] * p.x + m[4] * p.y + m[8] * p.z + m[12],
            m[1] * p.x + m[5] * p.y + m[9] * p.z + m[13],
            m[2] * p.x + m[6] * p.y + m[10] * p.z + m[14],
        )
    }

    /// Transform a direction: the upper 3x3 only, no translation.
    pub fn transform_vector(&self, v: Vec3) -> Vec3 {
        let m = &self.0;
        Vec3::new(
            m[0] * v.x + m[4] * v.y + m[8] * v.z,
            m[1] * v.x + m[5] * v.y + m[9] * v.z,
            m[2] * v.x + m[6] * v.y + m[10] * v.z,
        )
    }

    /// Transform a point to clip space, returning `(x, y, z, w)` before the
    /// perspective divide.
    pub fn transform_clip(&self, p: Vec3) -> (f32, f32, f32, f32) {
        let m = &self.0;
        (
            m[0] * p.x + m[4] * p.y + m[8] * p.z + m[12],
            m[1] * p.x + m[5] * p.y + m[9] * p.z + m[13],
            m[2] * p.x + m[6] * p.y + m[10] * p.z + m[14],
            m[3] * p.x + m[7] * p.y + m[11] * p.z + m[15],
        )
    }

    /// Right-handed perspective projection for WGPU clip space (depth 0..1).
    ///
    /// Matches [`Mat4::look_at`], where the camera looks down view-space -Z:
    /// a point `d` in front of the camera has `w = d`, and depth runs from 0 at
    /// `near` to 1 at `far`.
    pub fn perspective(fov_y_deg: f32, aspect: f32, near: f32, far: f32) -> Mat4 {
        let f = 1.0 / (fov_y_deg.to_radians() * 0.5).tan();
        let range = near - far;
        Mat4([
            f / aspect,
            0.0,
            0.0,
            0.0,
            0.0,
            f,
            0.0,
            0.0,
            0.0,
            0.0,
            far / range,
            -1.0,
            0.0,
            0.0,
            (far * near) / range,
            0.0,
        ])
    }

    /// Inverse of this matrix, via Gauss-Jordan elimination with partial
    /// pivoting. Used to reconstruct world-space positions from depth for
    /// TAA history reprojection.
    pub fn inverse(&self) -> Mat4 {
        let src = &self.0;
        // `a[row]` holds the augmented `[A | I]` row: columns 0..4 are `A`,
        // columns 4..8 are the identity, which becomes `A^-1` once `A`'s
        // side has been reduced to the identity.
        let mut a = [[0f32; 8]; 4];
        for row in 0..4 {
            for col in 0..4 {
                a[row][col] = src[col * 4 + row];
            }
            a[row][4 + row] = 1.0;
        }

        for col in 0..4 {
            let mut pivot = col;
            for row in (col + 1)..4 {
                if a[row][col].abs() > a[pivot][col].abs() {
                    pivot = row;
                }
            }
            a.swap(col, pivot);

            let div = a[col][col];
            if div.abs() > 1e-12 {
                for c in 0..8 {
                    a[col][c] /= div;
                }
            }
            for row in 0..4 {
                if row != col {
                    let factor = a[row][col];
                    for c in 0..8 {
                        a[row][c] -= factor * a[col][c];
                    }
                }
            }
        }

        let mut out = [0f32; 16];
        for row in 0..4 {
            for col in 0..4 {
                out[col * 4 + row] = a[row][4 + col];
            }
        }
        Mat4(out)
    }

    /// Right-handed look-at view matrix.
    pub fn look_at(eye: Vec3, target: Vec3, up: Vec3) -> Mat4 {
        let f = target.sub(eye).normalize(); // forward
        let s = f.cross(up).normalize(); // right
        let u = s.cross(f); // up

        Mat4([
            s.x,
            u.x,
            -f.x,
            0.0,
            s.y,
            u.y,
            -f.y,
            0.0,
            s.z,
            u.z,
            -f.z,
            0.0,
            -s.x * eye.x - s.y * eye.y - s.z * eye.z,
            -u.x * eye.x - u.y * eye.y - u.z * eye.z,
            f.x * eye.x + f.y * eye.y + f.z * eye.z,
            1.0,
        ])
    }
}

/// A local transform expressed as translation + Euler rotation (degrees) + scale.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Transform {
    pub translation: Vec3,
    /// Euler angles in degrees (XYZ order).
    pub rotation: Vec3,
    pub scale: Vec3,
}

impl Default for Transform {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Transform {
    pub const IDENTITY: Transform = Transform {
        translation: Vec3::ZERO,
        rotation: Vec3::ZERO,
        scale: Vec3::ONE,
    };

    /// decompose an affine matrix without silently discarding shear or singular axes.
    pub fn try_from_matrix(matrix: &Mat4) -> Option<Self> {
        let m = &matrix.0;
        if !m.iter().all(|v| v.is_finite()) || [m[3], m[7], m[11], m[15]] != [0.0, 0.0, 0.0, 1.0] {
            return None;
        }
        let mut axes = [
            Vec3::new(m[0], m[1], m[2]),
            Vec3::new(m[4], m[5], m[6]),
            Vec3::new(m[8], m[9], m[10]),
        ];
        let mut scales = axes.map(|v| (v.x as f64).hypot(v.y as f64).hypot(v.z as f64) as f32);
        if scales.iter().any(|s| !s.is_finite() || *s < 1e-8) {
            return None;
        }
        for i in 0..3 {
            axes[i] = axes[i].scale(1.0 / scales[i]);
        }
        // angular error must not depend on the length of a basis vector.
        if [(0, 1), (0, 2), (1, 2)]
            .into_iter()
            .any(|(a, b)| axes[a].dot(axes[b]).abs() > 2e-5)
        {
            return None;
        }
        if axes[0].dot(axes[1].cross(axes[2])) < 0.0 {
            scales[0] = -scales[0];
            axes[0] = axes[0].scale(-1.0);
        }
        let cos_y = axes[0].x.hypot(axes[0].y);
        let y = (-axes[0].z).atan2(cos_y);
        let (x, z) = if cos_y > 1e-6 {
            (axes[1].z.atan2(axes[2].z), axes[0].y.atan2(axes[0].x))
        } else {
            ((-axes[2].y).atan2(axes[1].y), 0.0)
        };
        let transform = Self {
            translation: Vec3::new(m[12], m[13], m[14]),
            rotation: Vec3::new(x.to_degrees(), y.to_degrees(), z.to_degrees()),
            scale: Vec3::new(scales[0], scales[1], scales[2]),
        };
        transform
            .to_matrix()
            .preserves_affine(matrix)
            .then_some(transform)
    }

    pub fn to_matrix(&self) -> Mat4 {
        Mat4::from_translation(self.translation)
            .mul(&Mat4::from_euler_xyz_deg(self.rotation))
            .mul(&Mat4::from_scale(self.scale))
    }

    /// From the translation / unit quaternion `[x, y, z, w]` / scale form that
    /// glTF and FBX store, converting the rotation to this type's Euler angles
    /// (the inverse of [`Mat4::from_euler_xyz_deg`]). At gimbal lock (Y at
    /// +-90 degrees) Z is taken as zero and X carries the whole rotation.
    pub fn from_trs(translation: [f32; 3], rotation: [f32; 4], scale: [f32; 3]) -> Transform {
        let [x, y, z, w] = rotation;
        let len = (x * x + y * y + z * z + w * w).sqrt();
        let (x, y, z, w) = if len > 1e-8 {
            (x / len, y / len, z / len, w / len)
        } else {
            (0.0, 0.0, 0.0, 1.0)
        };
        // Rotation matrix elements, named row then column.
        let r00 = 1.0 - 2.0 * (y * y + z * z);
        let r10 = 2.0 * (x * y + z * w);
        let r20 = 2.0 * (x * z - y * w);
        let r21 = 2.0 * (y * z + x * w);
        let r22 = 1.0 - 2.0 * (x * x + y * y);

        let euler_y = (-r20).clamp(-1.0, 1.0).asin();
        let (euler_x, euler_z) = if r20.abs() < 0.999_999 {
            (r21.atan2(r22), r10.atan2(r00))
        } else {
            let r11 = 1.0 - 2.0 * (x * x + z * z);
            let r12 = 2.0 * (y * z - x * w);
            ((-r12).atan2(r11), 0.0)
        };
        Transform {
            translation: Vec3::new(translation[0], translation[1], translation[2]),
            rotation: Vec3::new(
                euler_x.to_degrees(),
                euler_y.to_degrees(),
                euler_z.to_degrees(),
            ),
            scale: Vec3::new(scale[0], scale[1], scale[2]),
        }
    }

    /// Component-wise linear interpolation. Sufficient for small Euler deltas
    /// between adjacent keyframes; not a substitute for quaternion slerp on
    /// large rotations.
    pub fn lerp(&self, other: &Transform, t: f32) -> Transform {
        Transform {
            translation: self.translation.lerp(other.translation, t),
            rotation: self.rotation.lerp(other.rotation, t),
            scale: self.scale.lerp(other.scale, t),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn points_in_front_of_the_camera_project_inside_the_depth_range() {
        let eye = Vec3::new(2.0, 1.5, 3.0);
        let target = Vec3::new(0.0, 1.0, 0.0);
        let view = Mat4::look_at(eye, target, Vec3::new(0.0, 1.0, 0.0));
        let proj = Mat4::perspective(45.0, 1.6, 0.05, 100.0);
        let vp = proj.mul(&view);

        let dist = target.sub(eye).length();
        let (x, y, z, w) = vp.transform_clip(target);
        assert!(
            (w - dist).abs() < 1e-3,
            "w should be the distance in front, got {w}"
        );
        assert!(x.abs() < 1e-4 && y.abs() < 1e-4, "the target is centered");
        assert!(z / w > 0.0 && z / w < 1.0, "depth {} out of range", z / w);

        // Near and far planes land on 0 and 1.
        let fwd = target.sub(eye).normalize();
        let (_, _, zn, wn) = vp.transform_clip(eye.add(fwd.scale(0.05)));
        let (_, _, zf, wf) = vp.transform_clip(eye.add(fwd.scale(100.0)));
        assert!((zn / wn).abs() < 1e-3);
        assert!((zf / wf - 1.0).abs() < 1e-3);

        // Behind the camera has non-positive w.
        let (_, _, _, wb) = vp.transform_clip(eye.sub(fwd.scale(1.0)));
        assert!(wb < 0.0);
    }

    /// The rotation matrix of a unit quaternion, column-major.
    fn quat_matrix([x, y, z, w]: [f32; 4]) -> Mat4 {
        Mat4([
            1.0 - 2.0 * (y * y + z * z),
            2.0 * (x * y + z * w),
            2.0 * (x * z - y * w),
            0.0,
            2.0 * (x * y - z * w),
            1.0 - 2.0 * (x * x + z * z),
            2.0 * (y * z + x * w),
            0.0,
            2.0 * (x * z + y * w),
            2.0 * (y * z - x * w),
            1.0 - 2.0 * (x * x + y * y),
            0.0,
            0.0,
            0.0,
            0.0,
            1.0,
        ])
    }

    #[test]
    fn a_quaternion_becomes_the_euler_angles_that_rebuild_its_rotation() {
        let axis_angle = |axis: [f32; 3], deg: f32| {
            let (s, c) = (deg.to_radians() * 0.5).sin_cos();
            [axis[0] * s, axis[1] * s, axis[2] * s, c]
        };
        let z90 = Transform::from_trs([0.0; 3], axis_angle([0.0, 0.0, 1.0], 90.0), [1.0; 3]);
        assert!((z90.rotation.z - 90.0).abs() < 1e-3 && z90.rotation.x.abs() < 1e-3);

        // Arbitrary rotations, including both poles of the Y angle.
        let quats = [
            [0.1, 0.7, -0.3, 0.64],
            [-0.5, 0.5, 0.5, 0.5],
            axis_angle([0.0, 1.0, 0.0], 90.0),
            axis_angle([0.0, 1.0, 0.0], -90.0),
            axis_angle([0.0, 1.0, 0.0], 90.0).map(|v| v * 3.0),
            [0.0, 0.0, 0.0, 1.0],
        ];
        for q in quats {
            let t = Transform::from_trs([1.0, 2.0, 3.0], q, [1.0; 3]);
            let want = quat_matrix({
                let n = q.iter().map(|v| v * v).sum::<f32>().sqrt();
                q.map(|v| v / n)
            });
            let got = t.to_matrix();
            for i in 0..16 {
                let expect = if (12..15).contains(&i) {
                    [1.0, 2.0, 3.0][i - 12]
                } else {
                    want.0[i]
                };
                assert!(
                    (got.0[i] - expect).abs() < 1e-4,
                    "{q:?} element {i}: {} vs {expect}",
                    got.0[i]
                );
            }
        }
    }

    #[test]
    fn transform_vector_ignores_translation() {
        let m = Mat4::from_translation(Vec3::new(5.0, 0.0, 0.0))
            .mul(&Mat4::from_scale(Vec3::new(2.0, 1.0, 1.0)));
        assert_eq!(
            m.transform_vector(Vec3::new(1.0, 1.0, 0.0)),
            Vec3::new(2.0, 1.0, 0.0)
        );
        assert_eq!(
            m.transform_point(Vec3::new(1.0, 1.0, 0.0)),
            Vec3::new(7.0, 1.0, 0.0)
        );
    }

    #[test]
    fn inverse_round_trips() {
        let view = Mat4::look_at(
            Vec3::new(2.0, 1.5, 3.0),
            Vec3::ZERO,
            Vec3::new(0.0, 1.0, 0.0),
        );
        let vp = Mat4::perspective(45.0, 1.3, 0.05, 200.0).mul(&view);
        let id = vp.mul(&vp.inverse());
        for (i, v) in id.0.iter().enumerate() {
            let want = if i % 5 == 0 { 1.0 } else { 0.0 };
            assert!((v - want).abs() < 1e-3, "element {i} = {v}");
        }
    }
}

#[cfg(test)]
mod decomposition_tests {
    use super::*;
    #[test]
    fn affine_checks_reject_shear_perspective_and_degenerate_axes_at_every_scale() {
        for scale in [1e-7, 1e-4, 1.0, 1e4, 1e7, 1e20] {
            let matrix = Transform {
                rotation: Vec3::new(23.0, 12.0, -42.0),
                scale: Vec3::new(-scale, scale, scale),
                ..Transform::IDENTITY
            }
            .to_matrix();
            assert!(Transform::try_from_matrix(&matrix)
                .unwrap()
                .to_matrix()
                .preserves_affine(&matrix));
            let mut shear = matrix;
            for row in 0..3 {
                shear.0[4 + row] += 0.01 * matrix.0[row];
            }
            assert!(Transform::try_from_matrix(&shear).is_none());
        }
        for scale in [0.0, 1e-9, f32::INFINITY, f32::NAN] {
            assert!(
                Transform::try_from_matrix(&Mat4::from_scale(Vec3::new(scale, 1.0, 1.0))).is_none()
            );
        }
        let mut perspective = Mat4::IDENTITY;
        perspective.0[3] = 1e-7;
        assert!(Transform::try_from_matrix(&perspective).is_none());
    }

    #[test]
    fn decomposition_round_trips_reflections_and_near_gimbal_lock() {
        for y in [-90.0, -89.99, -30.0, 0.0, 89.99, 90.0] {
            for scale in [
                Vec3::ONE,
                Vec3::new(-2.0, 3.0, 0.5),
                Vec3::new(1.0, -2.0, -3.0),
            ] {
                let matrix = Transform {
                    translation: Vec3::new(0.5, -1.0, 2.0),
                    rotation: Vec3::new(23.0, y, -42.0),
                    scale,
                }
                .to_matrix();
                let transform = Transform::try_from_matrix(&matrix).unwrap();
                assert!(transform.to_matrix().approx_eq(&matrix, 1e-4));
            }
        }
    }
}
