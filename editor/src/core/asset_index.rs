//! The animation assets' connection to the project file index.
//!
//! The index owns id-to-path resolution and the derived `asset_deps` table.
//! This module is the editor side of that contract: it registers an asset's id
//! and re-extracts its dependency edges whenever the asset is opened, saved or
//! imported, resolves ids for the validators, and lists picker candidates and
//! "Used By" referrers. Nothing here is written into an asset file.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use engine_fs::{AssetDep, ProjectFileIndex};
use skeletal_assets::dependencies::KINDS;
use skeletal_assets::dependencies::{
    extension_of, extract, kind_of_extension, AssetSource, EdgeRole, Lookup, SkeletonRule,
};
use skeletal_assets::picker::{describe, PickerCandidate};

use super::library::FileStamp;

/// Resolves `(kind, id)` through the project index and reads the file.
pub struct ProjectAssetSource {
    index: Arc<ProjectFileIndex>,
}

impl ProjectAssetSource {
    pub fn open(root: &Path) -> Option<Self> {
        engine_fs::open_project_file_index(root)
            .ok()
            .flatten()
            .map(|index| Self { index })
    }

    pub fn index(&self) -> &ProjectFileIndex {
        &self.index
    }
}

impl AssetSource for ProjectAssetSource {
    fn read(&self, kind: &str, id: &str) -> Lookup {
        let Ok(paths) = self.index.paths_for_asset_id_kind(kind, id) else {
            return Lookup::Missing;
        };
        match paths.as_slice() {
            [] => Lookup::Missing,
            [one] => {
                let wanted = extension_of(kind);
                let actual = one.extension().and_then(|e| e.to_str());
                if wanted.is_some()
                    && actual.is_some_and(|a| !wanted.is_some_and(|w| w.eq_ignore_ascii_case(a)))
                {
                    return Lookup::WrongKind(one.display().to_string());
                }
                match engine_fs::virtual_fs::read_file(one) {
                    Ok(bytes) => Lookup::Found(bytes),
                    Err(_) => Lookup::Missing,
                }
            }
            many => Lookup::Ambiguous(many.iter().map(|p| p.display().to_string()).collect()),
        }
    }
}

fn dep_row(kind: &str, id: &str, edge: &skeletal_assets::dependencies::AssetEdge) -> AssetDep {
    AssetDep {
        source_kind: kind.to_string(),
        source_id: id.to_string(),
        target_kind: edge.target_kind.to_string(),
        target_id: edge.target_id.clone(),
        role: edge.role.as_str().to_string(),
        via: edge.via.clone(),
        expect: edge.skeleton.as_str().to_string(),
    }
}

/// What became of [`record_asset`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recorded {
    /// The index has the id and the references the file holds now.
    Done,
    /// The content is no asset of its type: another try gives the same.
    Unreadable,
    /// The file or the index could not be reached.
    Failed,
}

/// Register the asset at `path`: its typed id and its dependency edges.
/// Unreadable assets lose their edges (an unreadable file depends on nothing
/// known) and keep any id they had. Failures are logged, never fatal: the
/// index is derived data and is rebuilt on the next save.
pub fn record_asset(root: &Path, path: &Path) -> Recorded {
    let Some(kind) = kind_of(path) else {
        return Recorded::Unreadable;
    };
    let Ok(Some(index)) = engine_fs::open_project_file_index(root) else {
        return Recorded::Failed;
    };
    let result = (|| -> anyhow::Result<Recorded> {
        index.refresh_path(path)?;
        let bytes = engine_fs::virtual_fs::read_file(path)?;
        let recorded = match extract(kind, &bytes) {
            Ok(extracted) => {
                index.record_typed_asset_id(kind, &extracted.id, path)?;
                let rows: Vec<AssetDep> = extracted
                    .edges
                    .iter()
                    .map(|e| dep_row(kind, &extracted.id, e))
                    .collect();
                index.replace_asset_deps(path, kind, &extracted.id, &rows)?;
                note_content(kind, &extracted.id, &bytes);
                Recorded::Done
            }
            Err(message) => {
                log::debug!("not indexing dependencies of {}: {message}", path.display());
                index.clear_asset_deps(path)?;
                Recorded::Unreadable
            }
        };
        remember(path, describe_bytes(root, path, &bytes));
        Ok(recorded)
    })();
    result.unwrap_or_else(|error| {
        log::debug!("could not index {}: {error:#}", path.display());
        Recorded::Failed
    })
}

/// An asset that references another, for the Used By list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Referrer {
    pub kind: String,
    pub id: String,
    pub path: PathBuf,
    /// The authored field holding the reference.
    pub via: String,
    pub hint: bool,
}

/// Every recorded asset that references `(kind, id)`.
pub fn used_by(root: &Path, kind: &str, id: &str) -> Vec<Referrer> {
    let Some(source) = ProjectAssetSource::open(root) else {
        return Vec::new();
    };
    source
        .index()
        .asset_used_by(kind, id)
        .unwrap_or_default()
        .into_iter()
        .map(|d| Referrer {
            hint: EdgeRole::parse(&d.dep.role) == Some(EdgeRole::Hint),
            kind: d.dep.source_kind,
            id: d.dep.source_id,
            path: d.path,
            via: d.dep.via,
        })
        .collect()
}

/// What `(kind, id)` references, as recorded.
pub fn dependencies_of(
    root: &Path,
    kind: &str,
    id: &str,
) -> Vec<(String, String, String, SkeletonRule)> {
    let Some(source) = ProjectAssetSource::open(root) else {
        return Vec::new();
    };
    source
        .index()
        .asset_deps_of(kind, id)
        .unwrap_or_default()
        .into_iter()
        .map(|d| {
            (
                d.target_kind,
                d.target_id,
                d.via,
                SkeletonRule::parse(&d.expect).unwrap_or(SkeletonRule::Unconstrained),
            )
        })
        .collect()
}

/// The animation asset kind `path` holds, by its extension.
pub fn kind_of(path: &Path) -> Option<&'static str> {
    path.extension()
        .and_then(|e| e.to_str())
        .and_then(kind_of_extension)
}

/// The content hash and revision of each asset recorded this run.
type Revisions = Mutex<HashMap<(String, String), (u64, u64)>>;

fn revisions() -> &'static Revisions {
    static REVISIONS: OnceLock<Revisions> = OnceLock::new();
    REVISIONS.get_or_init(Revisions::default)
}

/// Goes up each time the asset is recorded with other content, so whatever was
/// read from it (or found it missing) can tell that it is out of date.
pub fn revision(kind: &str, id: &str) -> u64 {
    let known = revisions().lock().unwrap_or_else(|e| e.into_inner());
    known
        .get(&(kind.to_string(), id.to_string()))
        .map_or(0, |r| r.1)
}

fn note_content(kind: &str, id: &str, bytes: &[u8]) {
    let hash = crate::anim_editors::document::content_hash(bytes);
    let mut known = revisions().lock().unwrap_or_else(|e| e.into_inner());
    let entry = known.entry((kind.to_string(), id.to_string())).or_default();
    if entry.0 != hash {
        *entry = (hash, entry.1 + 1);
    }
}

/// How far the files of one project have been read into the index.
#[derive(Default)]
struct Scan {
    done_once: OnceLock<()>,
    seen: Mutex<Seen>,
}

#[derive(Default)]
struct Seen {
    /// [`engine_fs::events::generation`] before the last scan.
    generation: Option<u64>,
    /// The files as they were when they were recorded.
    files: HashMap<PathBuf, FileStamp>,
}

type Scans = Mutex<HashMap<PathBuf, Arc<Scan>>>;

fn scan_of(root: &Path) -> Arc<Scan> {
    static SCANS: OnceLock<Scans> = OnceLock::new();
    let scans = SCANS.get_or_init(Scans::default);
    let mut scans = scans.lock().unwrap_or_else(|e| e.into_inner());
    scans.entry(root.to_path_buf()).or_default().clone()
}

/// Whether every animation asset under `root` has been recorded.
pub fn is_indexed(root: &Path) -> bool {
    scan_of(root).done_once.get().is_some()
}

/// Record every animation asset under `root`, once per run: a project that was
/// copied or cloned has files whose ids nothing has read yet. It reads files, so
/// call it off the UI thread; a second caller waits for the first.
pub fn ensure_indexed(root: &Path) {
    if !is_indexed(root) {
        catch_up(root);
    }
}

/// Record the animation assets under `root` that are new or changed since the
/// last scan, by whatever wrote them. It reads files, so call it off the UI
/// thread.
///
/// It costs next to nothing while no file of the project changes: the engine's
/// change count is read before the index and the files, so a change during the
/// scan makes the next call scan again.
pub fn catch_up(root: &Path) {
    let scan = scan_of(root);
    let mut seen = scan.seen.lock().unwrap_or_else(|e| e.into_inner());
    let generation = engine_fs::events::generation();
    // Opening the index applies the changes that wait for it, which are those
    // counted above.
    let index = engine_fs::open_project_file_index(root).ok().flatten();
    if seen.generation == Some(generation) {
        return;
    }
    let mut all = index.is_some();
    if let Some(index) = index {
        // Only the files that are there now are carried over.
        let before = std::mem::take(&mut seen.files);
        for kind in KINDS {
            let Some(extension) = extension_of(kind) else {
                continue;
            };
            let Some(files) = super::library::listed(root, &index, extension) else {
                all = false;
                continue;
            };
            for (path, stamp) in files {
                // The index forgets the id of a file that is deleted, and the file
                // can come back as it was.
                let has_id = || {
                    let ids = index.asset_ids_for_path_kind(&path, kind);
                    ids.is_ok_and(|ids| !ids.is_empty())
                };
                if before.get(&path) == Some(&stamp) && has_id() {
                    seen.files.insert(path, stamp);
                    continue;
                }
                // Before it is read: a write after that gives another stamp.
                let settled = stamp.is_settled();
                match record_asset(root, &path) {
                    Recorded::Done if settled => {
                        seen.files.insert(path, stamp);
                    }
                    Recorded::Failed => all = false,
                    _ => {}
                }
            }
        }
    }
    seen.generation = all.then_some(generation);
    let _ = scan.done_once.set(());
}

/// What a picker shows for each file, so listings and reference rows are drawn
/// from memory. Filled by whatever reads an asset ([`record_asset`],
/// [`refresh_descriptions`], or the first [`picker_candidate`] of a file).
fn descriptions() -> &'static Mutex<HashMap<PathBuf, Option<PickerCandidate>>> {
    static KNOWN: OnceLock<Mutex<HashMap<PathBuf, Option<PickerCandidate>>>> = OnceLock::new();
    KNOWN.get_or_init(Default::default)
}

fn remember(path: &Path, described: Option<PickerCandidate>) {
    let mut known = descriptions().lock().unwrap_or_else(|e| e.into_inner());
    known.insert(path.to_path_buf(), described);
}

/// The description read earlier this run, if the file was read.
fn remembered(path: &Path) -> Option<Option<PickerCandidate>> {
    let known = descriptions().lock().unwrap_or_else(|e| e.into_inner());
    known.get(path).cloned()
}

fn describe_bytes(root: &Path, path: &Path, bytes: &[u8]) -> Option<PickerCandidate> {
    let relative = path
        .strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/");
    describe(&relative, bytes)
}

fn read_description(root: &Path, path: &Path) -> Option<PickerCandidate> {
    let bytes = engine_fs::virtual_fs::read_file(path).ok()?;
    describe_bytes(root, path, &bytes)
}

/// Describe the one asset at `path` for a picker, reading only that file, and
/// only the first time.
pub fn picker_candidate(root: &Path, path: &Path) -> Option<PickerCandidate> {
    remembered(path).unwrap_or_else(|| {
        let described = read_description(root, path);
        remember(path, described.clone());
        described
    })
}

/// Read every animation file's description again: files may have changed while
/// no editor watched them. Returns whether any did. Call it off the UI thread.
pub fn refresh_descriptions(root: &Path) -> bool {
    let mut changed = false;
    for extension in KINDS.into_iter().filter_map(extension_of) {
        for path in super::library::collect(root, extension) {
            let described = read_description(root, &path);
            if remembered(&path).as_ref() != Some(&described) {
                changed = true;
                remember(&path, described);
            }
        }
    }
    changed
}

/// Describe every indexed asset of `kind` for a picker. Unreadable files are
/// skipped; a picker shows what it can use. Until the project has been read
/// ([`ensure_indexed`]) only files read already are listed: this is called on
/// the UI thread, which must not read every file of a kind.
pub fn picker_candidates(root: &Path, kind: &str) -> Vec<PickerCandidate> {
    let Some(source) = ProjectAssetSource::open(root) else {
        return Vec::new();
    };
    let indexed = is_indexed(root);
    source
        .index()
        .assets_of_kind(kind)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(_, path)| {
            if indexed {
                picker_candidate(root, &path)
            } else {
                remembered(&path).flatten()
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scan_finds_new_files_and_ids_that_changed() {
        use skeletal_assets::assets::{save_skeleton_asset, SkeletonAsset};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let found = |id: &str| {
            let source = ProjectAssetSource::open(root).unwrap();
            matches!(source.read("skeleton", id), Lookup::Found(_))
        };
        catch_up(root);
        assert!(is_indexed(root));

        let first = SkeletonAsset::new(Default::default());
        let path = root.join("Hero.skeleton");
        save_skeleton_asset(&path, &first).unwrap();
        catch_up(root);
        assert!(found(first.id.as_str()));

        // At once, and as long as the first: only the content tells them apart.
        let second = SkeletonAsset::new(Default::default());
        save_skeleton_asset(&path, &second).unwrap();
        catch_up(root);
        assert!(found(second.id.as_str()));
        assert!(!found(first.id.as_str()));
    }

    #[test]
    fn a_file_that_comes_back_as_it_was_is_found_again() {
        use skeletal_assets::assets::{save_skeleton_asset, SkeletonAsset};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let asset = SkeletonAsset::new(Default::default());
        let path = root.join("Hero.skeleton");
        save_skeleton_asset(&path, &asset).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        // Old enough for its stamp to be kept.
        let long_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        let set_time = || {
            let file = std::fs::File::options().write(true).open(&path).unwrap();
            file.set_modified(long_ago).unwrap();
            drop(file);
            engine_fs::emit(path.clone(), engine_fs::FsChangeKind::Modified);
        };
        let found = || {
            catch_up(root);
            let source = ProjectAssetSource::open(root).unwrap();
            matches!(source.read("skeleton", asset.id.as_str()), Lookup::Found(_))
        };
        set_time();
        assert!(found());

        engine_fs::virtual_fs::delete_path(&path).unwrap();
        // With and without a scan while it is gone.
        for scanned in [true, false] {
            if scanned {
                assert!(!found());
            }
            engine_fs::virtual_fs::write_file(&path, &bytes).unwrap();
            set_time();
            assert!(found(), "scanned while it was gone: {scanned}");
            engine_fs::virtual_fs::delete_path(&path).unwrap();
        }
    }

    #[test]
    fn a_description_is_served_from_memory_until_it_is_refreshed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Hero.skeleton");
        let asset = skeletal_assets::assets::SkeletonAsset::new(Default::default());
        skeletal_assets::assets::save_skeleton_asset(&path, &asset).unwrap();
        let first = picker_candidate(dir.path(), &path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(picker_candidate(dir.path(), &path), Some(first));
        remember(&path, None);
        assert_eq!(picker_candidate(dir.path(), &path), None);
    }
}
