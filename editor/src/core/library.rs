//! Which project a file belongs to, and the project's files by extension.
//! What the files hold and refer to is [`super::asset_index`]'s.

use std::path::{Path, PathBuf};

/// Directories never scanned.
const SKIPPED_DIRS: [&str; 5] = ["target", "node_modules", ".git", ".pulsar", ".cargo"];

/// Stop scanning after this many files, so a huge project can't stall the editor.
const MAX_FILES: usize = 200_000;

/// The project directory `file` belongs to: the nearest ancestor with a
/// `Pulsar.toml`, else one with a `.pulsar` directory, else the file's own
/// directory. A folder that holds the system's temporary files (the user's
/// home or application data) is never taken for a project by its `.pulsar`
/// directory: stray data there would make every loose file below it scan it
/// all.
pub fn project_root(file: &Path) -> PathBuf {
    let start = file.parent().unwrap_or(file);
    start
        .ancestors()
        .find(|d| engine_fs::virtual_fs::is_file(&d.join("Pulsar.toml")))
        .or_else(|| {
            let temp = std::env::temp_dir();
            start
                .ancestors()
                .find(|d| !temp.starts_with(d) && engine_fs::virtual_fs::is_dir(&d.join(".pulsar")))
        })
        .unwrap_or(start)
        .to_path_buf()
}

pub(crate) fn same_file(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (
        engine_fs::virtual_fs::canonicalize(a),
        engine_fs::virtual_fs::canonicalize(b),
    ) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Every file with `extension` under `root`, in path order.
pub(super) fn collect(root: &Path, extension: &str) -> Vec<PathBuf> {
    let indexed = engine_fs::open_project_file_index(root)
        .ok()
        .flatten()
        .and_then(|index| {
            index
                .query(&engine_fs::FileIndexQuery {
                    extension: Some(extension.to_owned()),
                    sort: engine_fs::FileIndexSort::Path,
                    ..Default::default()
                })
                .ok()
        });
    let entries = indexed.map(|files| files.into_iter().map(|file| file.path).collect::<Vec<_>>());
    let mut out: Vec<PathBuf> = match entries {
        Some(paths) => paths
            .into_iter()
            .filter(|path| !is_skipped_index_path(Path::new(path)))
            .map(|path| root.join(path.replace('/', std::path::MAIN_SEPARATOR_STR)))
            .take(MAX_FILES)
            .collect(),
        None => {
            // Remote providers and an unavailable local index retain the
            // provider manifest path; normal local projects use the shared DB.
            let Ok(entries) = engine_fs::virtual_fs::manifest(root) else {
                return Vec::new();
            };
            entries
                .into_iter()
                .filter(|e| !e.is_dir)
                .filter(|e| {
                    let path = Path::new(&e.path);
                    !is_skipped_index_path(path)
                        && path
                            .extension()
                            .is_some_and(|x| x.eq_ignore_ascii_case(extension))
                })
                .map(|e| root.join(e.path))
                .take(MAX_FILES)
                .collect()
        }
    };
    out.sort();
    out
}

fn is_skipped_index_path(path: &Path) -> bool {
    path.components().any(|c| {
        let name = c.as_os_str().to_string_lossy();
        SKIPPED_DIRS.contains(&name.as_ref()) || name.starts_with('.')
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_project_root_is_found_from_a_file_inside_it() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Pulsar.toml"), "").unwrap();
        let file = dir.path().join("anim/rigs/Human.skeleton");
        assert_eq!(project_root(&file), dir.path());
        let loose = tempfile::tempdir().unwrap();
        assert_eq!(project_root(&loose.path().join("A.skeleton")), loose.path());
    }
}
