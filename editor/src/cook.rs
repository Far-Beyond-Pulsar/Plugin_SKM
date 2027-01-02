//! What packaging ships for this plugin's assets that are more than their one file.

#![cfg_attr(test, expect(clippy::disallowed_methods))]

use plugin_editor_api::file_types::{copy_file_for_cook, CookOutput, CookedFile};
use plugin_editor_api::CookContext;

use crate::core::skmesh::clusters_file;

/// A skeletal mesh ships with its cluster data where it has one: packaging prepared it before
/// this runs, and a game prepares nothing.
pub fn skeletal_mesh(context: &CookContext<'_>) -> Result<CookOutput, String> {
    let mut cooked = copy_file_for_cook(context)?;
    let clusters = clusters_file(context.source_path);
    if engine_fs::virtual_fs::is_file(&clusters) {
        cooked.files.push(CookedFile {
            path: clusters_file(context.content_path),
            bytes: engine_fs::virtual_fs::read_file(&clusters)
                .map_err(|error| format!("{}: {error}", clusters.display()))?,
        });
    }
    Ok(cooked)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn a_mesh_ships_with_its_cluster_data() {
        let project = tempfile::tempdir().unwrap();
        let source_path = &project.path().join("hero.skmesh");
        std::fs::write(source_path, b"mesh").unwrap();
        let context = CookContext {
            project_root: project.path(),
            source_path,
            content_path: Path::new("assets/characters/hero.skmesh"),
            optimization: Default::default(),
        };
        let shipped = || {
            let files = skeletal_mesh(&context).unwrap().files;
            files
                .into_iter()
                .map(|file| (file.path, file.bytes))
                .collect::<Vec<_>>()
        };
        let mesh = ("assets/characters/hero.skmesh".into(), b"mesh".to_vec());
        assert_eq!(shipped(), [mesh.clone()]);
        std::fs::write(project.path().join("hero.skmesh.vgeo"), b"clusters").unwrap();
        let clusters = (
            "assets/characters/hero.skmesh.vgeo".into(),
            b"clusters".to_vec(),
        );
        assert_eq!(shipped(), [mesh, clusters]);
    }
}
