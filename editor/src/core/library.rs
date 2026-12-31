//! Which project a file belongs to, and the project's files by extension.
//! What the files hold and refer to is [`super::asset_index`]'s.

use std::path::{Component, Path, PathBuf};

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

/// [`project_root`] of the file an editor shows: the open project when the file
/// is in it. That needs no disk access, as an editor is made on the UI thread.
/// Only a file outside it is looked up on disk.
pub fn editor_project_root(file: &Path) -> PathBuf {
    let open = engine_state::get_project_path().map_or_else(PathBuf::new, PathBuf::from);
    root_in(file, &open)
}

fn root_in(file: &Path, open_project: &Path) -> PathBuf {
    let is_inside =
        !open_project.as_os_str().is_empty() && path_key(file).starts_with(path_key(open_project));
    if is_inside {
        open_project.to_path_buf()
    } else {
        project_root(file)
    }
}

/// `path` with `.` and `..` applied and, on Windows, its case folded and the
/// verbatim prefix dropped.
fn path_key(path: &Path) -> PathBuf {
    let mut key = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !key.pop() {
                    key.push(component);
                }
            }
            other => key.push(other),
        }
    }
    if cfg!(windows) {
        let folded = key.to_string_lossy().to_lowercase();
        return PathBuf::from(folded.strip_prefix(r"\\?\").unwrap_or(&folded));
    }
    key
}

/// Whether two paths name one file. Reads the disk: call it off the UI thread.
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

/// What the project index says of a file's content, without reading it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FileStamp {
    size: u64,
    /// Unix seconds.
    modified: Option<i64>,
}

impl FileStamp {
    /// Whether another write would change the stamp. One in the same second,
    /// with the same size, would not.
    pub(super) fn is_settled(self) -> bool {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        let now = now.map_or(0, |now| now.as_secs() as i64);
        self.modified.is_some_and(|modified| modified + 2 < now)
    }
}

/// The files `index` has with `extension` under `root`. `None` when it cannot
/// say.
pub(super) fn listed(
    root: &Path,
    index: &engine_fs::ProjectFileIndex,
    extension: &str,
) -> Option<Vec<(PathBuf, FileStamp)>> {
    let files = index
        .query(&engine_fs::FileIndexQuery {
            extension: Some(extension.to_owned()),
            sort: engine_fs::FileIndexSort::Path,
            ..Default::default()
        })
        .ok()?;
    let files = files
        .into_iter()
        .filter(|file| !is_skipped_index_path(Path::new(&file.path)))
        .map(|file| {
            let path = file.path.replace('/', std::path::MAIN_SEPARATOR_STR);
            let stamp = FileStamp {
                size: file.size,
                modified: file.modified,
            };
            (root.join(path), stamp)
        });
    Some(files.take(MAX_FILES).collect())
}

/// Every file with `extension` under `root`, in path order.
pub(super) fn collect(root: &Path, extension: &str) -> Vec<PathBuf> {
    let indexed = engine_fs::open_project_file_index(root)
        .ok()
        .flatten()
        .and_then(|index| listed(root, &index, extension));
    let mut out: Vec<PathBuf> = match indexed {
        Some(files) => files.into_iter().map(|(path, _)| path).collect(),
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
    fn a_file_of_the_open_project_needs_no_disk_access() {
        // Nothing here exists, so a lookup on disk would find another root.
        let root = std::env::temp_dir().join("skm_editor_no_such_project");
        assert_eq!(root_in(&root.join("anim/./Human.skeleton"), &root), root);
    }

    #[test]
    fn the_project_root_is_found_from_a_file_inside_it() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Pulsar.toml"), "").unwrap();
        let file = dir.path().join("anim/rigs/Human.skeleton");
        assert_eq!(project_root(&file), dir.path());
        assert_eq!(root_in(&file, &dir.path().join("another")), dir.path());
        let loose = tempfile::tempdir().unwrap();
        assert_eq!(project_root(&loose.path().join("A.skeleton")), loose.path());
    }
}
