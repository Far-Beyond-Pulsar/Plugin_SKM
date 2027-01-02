//! Property editors for the animation assets a component names: the Skeletal
//! Mesh and Animation Graph slots of a skeletal mesh component
//! (`Option<AssetRef<SkeletalMeshAssetKind>>`,
//! `Option<AssetRef<AnimationGraphAssetKind>>`).
//!
//! Each is the editor's generic typed reference editor
//! (`ui_common::asset_ref_editor`). The mesh editor also shows the Skeleton
//! the mesh is bound to, read from the mesh file's header: the mesh is the
//! only authority for it, so the row is read-only and the component never
//! stores it.
//!
//! The editors are attached to their types (`UiPropertyEditorHint`, a
//! reflection type attachment): they are this crate's, linked only with the
//! plugin's `editor` feature.

#![cfg_attr(test, expect(clippy::disallowed_methods))]

use std::path::Path;

use gpui::{App, Window};
use pulsar_reflection::{
    AnimationGraphAssetKind, AssetKind, AssetRef, BoundPropertyEditor, PropertyEditorArgs,
    PropertyEditorFactory, SkeletalMeshAssetKind, SkeletonAssetKind,
};
use ui_common::asset_ref_editor::{asset_ref_editor, no_details};

/// The Skeleton a mesh file is bound to: its file name when the project index
/// resolves it, a note when the mesh has none or the skeleton is missing. Runs
/// in the editor task the reference editor reads details in, and reads only
/// the mesh's header.
fn describe_mesh(mesh_path: &Path, root: &Path) -> Vec<(&'static str, String)> {
    let header = skeletal_assets::skmesh::SkeletalMeshAsset::peek_header_at(mesh_path);
    let text = match header {
        Err(_) => "mesh unreadable".to_owned(),
        Ok((_, skeleton)) => match skeleton {
            None => "none: pick one in the mesh editor".to_owned(),
            Some(id) => engine_fs::open_project_file_index(root)
                .ok()
                .flatten()
                .and_then(|index| {
                    index
                        .path_for_asset_id_kind(SkeletonAssetKind::KIND, &id.to_string())
                        .ok()
                        .flatten()
                })
                .and_then(|path| path.file_name().map(|n| n.to_string_lossy().into_owned()))
                .unwrap_or_else(|| format!("missing ({id})")),
        },
    };
    vec![("Skeleton (from mesh)", text)]
}

fn skeletal_mesh_editor(
    args: &PropertyEditorArgs<'_>,
    window: &mut Window,
    cx: &mut App,
) -> BoundPropertyEditor {
    asset_ref_editor::<SkeletalMeshAssetKind>(args, "No mesh", describe_mesh, window, cx)
}

fn animation_graph_editor(
    args: &PropertyEditorArgs<'_>,
    window: &mut Window,
    cx: &mut App,
) -> BoundPropertyEditor {
    asset_ref_editor::<AnimationGraphAssetKind>(args, "No animation graph", no_details, window, cx)
}

pulsar_reflection::inventory::submit! {
    pulsar_reflection::UiPropertyEditorHint {
        type_id: std::any::TypeId::of::<Option<AssetRef<SkeletalMeshAssetKind>>>(),
        fn_ptr: pulsar_reflection::erase_property_editor_fn_ptr(
            skeletal_mesh_editor as PropertyEditorFactory
        ),
    }
}

pulsar_reflection::inventory::submit! {
    pulsar_reflection::UiPropertyEditorHint {
        type_id: std::any::TypeId::of::<Option<AssetRef<AnimationGraphAssetKind>>>(),
        fn_ptr: pulsar_reflection::erase_property_editor_fn_ptr(
            animation_graph_editor as PropertyEditorFactory
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::describe_mesh;

    #[test]
    fn the_skeleton_row_reads_only_the_mesh_header() {
        let header = br#"{"id":"7c1d9e42-3a5b-4f60-9b8e-1d2c3e4f5a6b","skeleton":null,"joints":[],"material_slots":[],"lods":[]}"#;
        let mut bytes = b"PSKM".to_vec();
        bytes.extend_from_slice(&1u32.to_le_bytes());
        bytes.extend_from_slice(&(header.len() as u64).to_le_bytes());
        bytes.extend_from_slice(header);
        // Geometry nobody should read: a whole load rejects it.
        bytes.extend_from_slice(&[0; 7]);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("body.skmesh");
        std::fs::write(&path, bytes).unwrap();

        assert_eq!(
            describe_mesh(&path, dir.path()),
            [(
                "Skeleton (from mesh)",
                "none: pick one in the mesh editor".to_owned()
            )]
        );
    }
}
