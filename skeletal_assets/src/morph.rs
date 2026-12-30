//! Morph targets (blend shapes) of a skeletal mesh: other places for some of
//! its vertices, mixed in by weight before the skin moves them.
//!
//! A mesh names its targets in [`SkeletalMeshAsset::morph_targets`]; each LOD
//! has the vertices every target moves in [`MeshLod::morphs`]. A curve of an
//! animation with a target's name is that target's weight, so faces blend,
//! layer and retarget with the poses that carry them. A target no curve
//! names has weight 0.

use std::borrow::Cow;

use crate::skmesh::{MeshLod, SkeletalMeshAsset, SkinnedVertex};

/// What one morph target at weight 1 adds to one vertex.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MorphDelta {
    pub vertex: u32,
    pub position: [f32; 3],
    pub normal: [f32; 3],
}

/// Weights under this move nothing.
pub const MORPH_STILL: f32 = 1e-4;

/// The weight of each of `mesh`'s morph targets, in their order, by name.
pub fn weights_of(mesh: &SkeletalMeshAsset, weight: impl Fn(&str) -> f32) -> Vec<f32> {
    let finite = |w: f32| if w.is_finite() { w } else { 0.0 };
    let names = mesh.morph_targets.iter();
    names.map(|name| finite(weight(name))).collect()
}

/// `lod`'s vertices with its morph targets at `weights`, before skinning.
/// The CPU reference for the drawn mesh, and what picking tests against.
pub fn morphed<'l>(lod: &'l MeshLod, weights: &[f32]) -> Cow<'l, [SkinnedVertex]> {
    let mut vertices = Cow::Borrowed(&lod.vertices[..]);
    for (deltas, &weight) in lod.morphs.iter().zip(weights) {
        if weight.abs() < MORPH_STILL {
            continue;
        }
        let vertices = vertices.to_mut();
        for delta in deltas {
            let Some(vertex) = vertices.get_mut(delta.vertex as usize) else {
                continue;
            };
            for axis in 0..3 {
                vertex.position[axis] += delta.position[axis] * weight;
                vertex.normal[axis] += delta.normal[axis] * weight;
            }
        }
    }
    vertices
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_add_up_by_weight() {
        let vertex = |x: f32| SkinnedVertex {
            position: [x, 0.0, 0.0],
            normal: [0.0, 0.0, 1.0],
            ..Default::default()
        };
        let delta = |vertex, y| MorphDelta {
            vertex,
            position: [0.0, y, 0.0],
            normal: [0.0, 1.0, 0.0],
        };
        let lod = MeshLod {
            vertices: vec![vertex(0.0), vertex(1.0)],
            morphs: vec![vec![delta(1, 2.0)], vec![delta(0, 1.0), delta(1, 1.0)]],
            ..Default::default()
        };
        assert!(matches!(morphed(&lod, &[0.0, 0.0]), Cow::Borrowed(_)));
        let moved = morphed(&lod, &[0.5, -1.0]);
        assert_eq!(moved[0].position, [0.0, -1.0, 0.0]);
        assert_eq!(moved[1].position, [1.0, 0.0, 0.0]);
        assert_eq!(moved[1].normal, [0.0, -0.5, 1.0]);

        let mut mesh = SkeletalMeshAsset::new(None);
        mesh.morph_targets = vec!["smile".into(), "blink".into()];
        let weights = weights_of(&mesh, |name| if name == "blink" { 0.25 } else { f32::NAN });
        assert_eq!(weights, [0.0, 0.25]);
    }
}
