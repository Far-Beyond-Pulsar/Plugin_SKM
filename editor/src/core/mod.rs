//! The plugin's core: the project's assets by id, reference checks and migration. The
//! asset formats, ids, math and skinning live in the `skeletal_assets` crate
//! (shared with the importer) and are re-exported here under their old paths.

pub mod asset_index;
pub mod library;
pub mod material_ids;
pub mod migrate;
#[cfg(test)]
pub mod sample;
pub mod serialization;

pub use skeletal_assets::{animation, assets, ids, math, skeleton, skinning, skmesh};

pub use animation::{
    bone_world_transform, evaluate_world_transforms, AnimationClip, BoneTrack, KeyInterpolation,
    Keyframe,
};
pub use ids::{SkeletalMeshId, SkeletonId};
pub use math::{Mat4, Transform, Vec3};
pub use skeleton::Skeleton;

pub(crate) mod hierarchy_references;
