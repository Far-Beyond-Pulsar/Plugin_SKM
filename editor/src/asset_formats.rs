//! The animation files an assistant can read, check and write
//! ([`plugin_editor_api::AssetFormat`]). The layouts are described beside the
//! codecs in `skeletal_assets`; here they meet the project and the open editors.

use std::borrow::Cow;
use std::collections::HashMap;

use plugin_editor_api::{
    AssetEditor, AssetFile, AssetFormat, AssetProblem, CheckedAsset, ProblemLevel,
};
use pulsar_reflection::{
    AnimationGraphAssetKind, AnimationMontageAssetKind, AnimationSequenceAssetKind, AssetKind,
    BlendSpaceAssetKind, IkRetargeterAssetKind, IkRigAssetKind, RetargetProfileAssetKind,
    SkeletonAssetKind,
};
use serde_json::Value;
use skeletal_assets::authoring::{self, Authored};
use skeletal_assets::codec::peek_uuid;
use skeletal_assets::dependencies::{AssetSource, Lookup};
use skeletal_assets::diagnostics::Diagnostic;
use skeletal_assets::issue::Severity;
use skeletal_assets::report::asset_report;

use crate::core::asset_index::{self, ProjectAssetSource};
use crate::core::library::same_file;
use crate::editors::blend_space::BlendSpaceEditor;
use crate::editors::graph::GraphEditor;
use crate::editors::ik_rig::IkRigEditor;
use crate::editors::montage::MontageEditor;
use crate::editors::retarget::RetargetEditor;
use crate::editors::sequence::SequenceEditor;
use crate::editors::skeleton::SkeletonEditor;

/// The formats, for the plugin's root (`origin`) to register.
pub fn formats(origin: &'static str) -> [AssetFormat; 8] {
    [
        format::<AnimationGraphAssetKind>(
            origin,
            "Animation Graph",
            "What a character's pose is made of while the game runs: clips, blends and a state machine, driven by parameters.",
            AssetEditor::of::<GraphEditor>(),
        ),
        format::<BlendSpaceAssetKind>(
            origin,
            "Blend Space",
            "Clips placed along one or two inputs, such as speed and direction, and mixed by them.",
            AssetEditor::of::<BlendSpaceEditor>(),
        ),
        format::<AnimationMontageAssetKind>(
            origin,
            "Animation Montage",
            "Clips on a timeline that a script plays over a character's animation, such as an attack or a reload, with sections and events.",
            AssetEditor::of::<MontageEditor>(),
        ),
        format::<SkeletonAssetKind>(
            origin,
            "Skeleton",
            "The bones of a character and their rest pose, with sockets to attach things to and named bone masks.",
            AssetEditor::of::<SkeletonEditor>(),
        ),
        format::<AnimationSequenceAssetKind>(
            origin,
            "Animation Sequence",
            "One clip: the keys of each bone over time, with events, curves and root motion.",
            AssetEditor::of::<SequenceEditor>(),
        ),
        format::<IkRigAssetKind>(
            origin,
            "IK Rig",
            "The bone chains of a skeleton, the goals that pull them and the solvers that bend them.",
            AssetEditor::of::<IkRigEditor>(),
        ),
        format::<IkRetargeterAssetKind>(
            origin,
            "IK Retargeter",
            "How a character with one IK rig plays the clips of a character with another, chain by chain, with the feet kept on the ground.",
            AssetEditor::of::<RetargetEditor>(),
        ),
        format::<RetargetProfileAssetKind>(
            origin,
            "Retarget Profile",
            "How a character with one skeleton plays the clips of a character with another, bone by bone or chain by chain.",
            AssetEditor::of::<RetargetEditor>(),
        ),
    ]
}

fn format<K: AssetKind>(
    origin: &'static str,
    title: &'static str,
    summary: &'static str,
    editor: AssetEditor,
) -> AssetFormat {
    AssetFormat {
        origin,
        extension: K::EXTENSIONS[0],
        title,
        summary,
        describe: describe::<K>,
        check: check::<K>,
        editor: Some(editor),
    }
}

fn describe<K: AssetKind>() -> String {
    authoring::describe(K::KIND)
}

fn check<K: AssetKind>(at: &AssetFile, text: &str) -> Result<CheckedAsset, String> {
    let held = held_text(at);
    let held_id = held.as_deref().and_then(peek_uuid);
    let read = authoring::read(K::KIND, &with_id(text, held_id.as_deref()))?;

    asset_index::catch_up(&at.project);
    let project = ProjectAssetSource::open(&at.project);
    let project = project.as_ref();
    let place = authoring::pointers(K::KIND, &read.text);
    let mut found = report(project, K::KIND, &read);
    if let Some(project) = project {
        found.extend(id_findings(
            at,
            project,
            held_id.as_deref(),
            K::KIND,
            &read.id,
        ));
    }
    // What was wrong before does not keep the rest from being changed.
    if let Some(held) = held.filter(|_| found.iter().any(is_error)) {
        let before = authoring::read(K::KIND, &set_id(&held, &read.id));
        let before = before.map(|before| report(project, K::KIND, &before));
        let before = before.unwrap_or_default();
        for finding in found.iter_mut().filter(|finding| is_error(finding)) {
            if before.contains(finding) {
                finding.severity = Severity::Warning;
            }
        }
    }
    Ok(checked(read.text, found, place))
}

fn is_error(finding: &Diagnostic) -> bool {
    finding.severity == Severity::Error
}

/// What the file has on disk.
fn held_text(at: &AssetFile) -> Option<String> {
    let bytes = engine_fs::virtual_fs::read_file(&at.path).ok()?;
    String::from_utf8(bytes).ok()
}

/// `text` with the id the file has, when the text gives none: everything refers
/// to a file by its id. Any other text is left as it is.
fn with_id<'a>(text: &'a str, held: Option<&str>) -> Cow<'a, str> {
    let given = serde_json::from_str::<Value>(text);
    match (given, held) {
        (Ok(Value::Object(file)), Some(held)) if !file.contains_key("id") => {
            Cow::Owned(set_id(text, held))
        }
        _ => Cow::Borrowed(text),
    }
}

/// `text` with this id, if it is an object.
fn set_id(text: &str, id: &str) -> String {
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(mut file)) => {
            file.insert("id".to_string(), Value::from(id));
            Value::Object(file).to_string()
        }
        _ => text.to_string(),
    }
}

/// `found` as the tools report it, worst first. `place` turns a finding's
/// location into a place in the file.
fn checked(
    text: String,
    mut found: Vec<Diagnostic>,
    place: impl Fn(&str) -> String,
) -> CheckedAsset {
    found.sort_by_key(|finding| std::cmp::Reverse(finding.severity));
    let problems = found.into_iter().map(|finding| AssetProblem {
        level: match finding.severity {
            Severity::Error => ProblemLevel::Error,
            Severity::Warning => ProblemLevel::Warning,
            Severity::Info => ProblemLevel::Note,
        },
        at: finding.location.as_deref().map(&place).unwrap_or_default(),
        message: match finding.repair {
            Some(repair) => format!("{}. {repair}", finding.message.trim_end_matches('.')),
            None => finding.message,
        },
    });
    CheckedAsset {
        text,
        problems: problems.collect(),
    }
}

/// The project with the asset `id` as it is proposed, not as it is on disk.
struct Proposed<'a> {
    project: &'a ProjectAssetSource,
    kind: &'a str,
    id: &'a str,
    text: &'a str,
}

impl AssetSource for Proposed<'_> {
    fn read(&self, kind: &str, id: &str) -> Lookup {
        if kind == self.kind && id == self.id {
            return Lookup::Found(self.text.as_bytes().to_vec());
        }
        self.project.read(kind, id)
    }
}

/// Everything there is to say about the asset itself and what it refers to.
/// Without the project's files, only its own checks.
fn report(project: Option<&ProjectAssetSource>, kind: &str, asset: &Authored) -> Vec<Diagnostic> {
    let bytes = asset.text.as_bytes();
    let mut found = asset.notes.clone();
    let Some(project) = project else {
        let nothing: HashMap<(String, String), Vec<u8>> = HashMap::new();
        found.extend(asset_report(&nothing, kind, bytes));
        // It says that everything is missing.
        found.retain(|finding| !finding.code.starts_with("dep."));
        found.push(Diagnostic::new(
            Severity::Info,
            "asset.no_index",
            "The files this one refers to were not checked: the project's file index cannot be opened",
        ));
        return found;
    };
    let proposed = Proposed {
        project,
        kind,
        id: &asset.id,
        text: &asset.text,
    };
    found.extend(asset_report(&proposed, kind, bytes));
    let own = format!("{kind}:{}", asset.id);
    for finding in found.iter_mut().filter(|finding| is_error(finding)) {
        if is_elsewhere(finding, &own) {
            finding.severity = Severity::Warning;
        }
    }
    found
}

/// Whether the fault is in another asset than `own` (`<kind>:<id>`): one it
/// refers to, or one further on. Writing this one neither makes nor mends it.
fn is_elsewhere(finding: &Diagnostic, own: &str) -> bool {
    match finding.code {
        // Its location is any asset of the loop.
        "dep.cycle" => !finding.message.contains(own),
        code if code.starts_with("dep.") => {
            let at = finding.location.as_deref().unwrap_or_default();
            // With what follows it: the field of this asset with the reference.
            !at.strip_prefix(own).is_some_and(|via| via.starts_with('/'))
        }
        _ => false,
    }
}

/// What is wrong with the id of the file `at`, which was `held`.
fn id_findings(
    at: &AssetFile,
    project: &ProjectAssetSource,
    held: Option<&str>,
    kind: &str,
    id: &str,
) -> Vec<Diagnostic> {
    let mut found = Vec::new();
    let is_kept = held.is_some_and(|held| held.eq_ignore_ascii_case(id));
    // No error: a copied file is given an id of its own this way.
    if let Some(held) = held.filter(|_| !is_kept) {
        found.push(
            Diagnostic::warning(
                "asset.id_changed",
                format!("The id of this file was `{held}`: files that name it by that lose it"),
            )
            .at("/id")
            .repair("Leave the id out to keep it"),
        );
    }
    let others = project.index().paths_for_asset_id_kind(kind, id);
    let mut others = others.unwrap_or_default();
    others.retain(|path| !same_file(path, &at.path));
    if let Some(other) = others.first() {
        // A copy that has it already can still be changed.
        let severity = if is_kept {
            Severity::Warning
        } else {
            Severity::Error
        };
        found.push(
            Diagnostic::new(
                severity,
                "asset.id_taken",
                format!("`{}` has this id already", other.display()),
            )
            .at("/id")
            .repair("Give this file a new UUID"),
        );
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::Path;

    fn format_of(extension: &str) -> AssetFormat {
        let mut formats = formats("test").into_iter();
        formats
            .find(|format| format.extension == extension)
            .unwrap()
    }

    fn description(format: &AssetFormat) -> Value {
        serde_json::from_str(&(format.describe)()).unwrap()
    }

    fn example(format: &AssetFormat) -> Value {
        description(format)["example"].clone()
    }

    fn file(project: &Path, relative: &str) -> AssetFile {
        AssetFile {
            project: project.to_path_buf(),
            path: project.join(relative),
            relative: relative.to_string(),
        }
    }

    /// A project with every example, and what the examples need besides: copies
    /// of an example with another id.
    fn project_with_the_examples() -> tempfile::TempDir {
        let project = tempfile::tempdir().unwrap();
        let mut made = std::collections::HashSet::new();
        let mut put = |extension: &str, id: &str| {
            let mut text = example(&format_of(extension));
            text["id"] = json!(id);
            if made.insert(id.to_string()) {
                let path = project.path().join(format!("{id}.{extension}"));
                std::fs::write(path, text.to_string()).unwrap();
            }
        };
        for format in formats("test") {
            put(format.extension, example(&format)["id"].as_str().unwrap());
            let told = description(&format);
            let needs = told.get("example_needs").and_then(Value::as_object);
            for (id, what) in needs.into_iter().flatten() {
                // "the example of .<extension> with this id ..."
                let what = what.as_str().unwrap();
                let extension = what.split(['.', ' ']).nth(4).unwrap();
                put(extension, id);
            }
        }
        project
    }

    fn at_example(project: &Path, format: &AssetFormat) -> AssetFile {
        let id = example(format)["id"].as_str().unwrap().to_string();
        file(project, &format!("{id}.{}", format.extension))
    }

    #[test]
    fn every_example_passes_its_own_check_among_the_files_it_needs() {
        let project = project_with_the_examples();
        for format in formats("test") {
            let at = at_example(project.path(), &format);
            let checked = (format.check)(&at, &example(&format).to_string()).unwrap();
            let bad: Vec<_> = checked
                .problems
                .iter()
                .filter(|problem| problem.level != ProblemLevel::Note)
                .collect();
            assert!(bad.is_empty(), "{}: {bad:?}", format.extension);
            // What it writes, it reads and writes the same.
            let again = (format.check)(&at, &checked.text).unwrap();
            assert_eq!(again.text, checked.text, "{}", format.extension);
        }
    }

    #[test]
    fn each_new_file_has_an_id_of_its_own_and_can_be_written_while_closed() {
        use plugin_editor_api::EditorPlugin;
        let project = tempfile::tempdir().unwrap();
        let formats = formats("test");
        let mut ids = std::collections::HashSet::new();
        let mut checked_formats = 0;
        let types = crate::SkeletalAnimationPlugin.file_types();
        for definition in types.iter().filter(|definition| definition.is_creatable()) {
            let name = &definition.extension;
            // The same definition makes all files of its type.
            for _ in 0..2 {
                let path = definition
                    .create_asset(project.path(), None, |_| false)
                    .unwrap();
                let text = std::fs::read_to_string(&path).unwrap();
                let id = peek_uuid(&text).unwrap_or_else(|| panic!("{name} has no id: {text}"));
                assert!(ids.insert(id), "{name}: two new files have one id");

                // A pose database is no format of the asset tools.
                let Some(format) = formats.iter().find(|format| format.extension == name) else {
                    continue;
                };
                checked_formats += 1;
                let relative = path.file_name().unwrap().to_str().unwrap();
                let at = file(project.path(), relative);
                let checked = (format.check)(&at, &text)
                    .unwrap_or_else(|why| panic!("{name} is refused: {why}"));
                assert!(checked.works(), "{name}");
                let of_id = checked.problems.iter().find(|problem| problem.at == "/id");
                assert!(of_id.is_none(), "{name}: {}", of_id.unwrap().message);
            }
        }
        assert_eq!(checked_formats, 2 * formats.len());
    }

    #[test]
    fn every_format_keeps_its_id_and_refuses_what_it_cannot_read() {
        let project = project_with_the_examples();
        for format in formats("test") {
            let name = format.extension;
            let at = at_example(project.path(), &format);
            assert!((format.check)(&at, "[]").is_err(), "{name}");
            assert!((format.check)(&at, "not JSON").is_err(), "{name}");

            let mut text = example(&format);
            let id = text.as_object_mut().unwrap().remove("id").unwrap();
            let checked = (format.check)(&at, &text.to_string()).unwrap();
            let kept: Value = serde_json::from_str(&checked.text).unwrap();
            assert_eq!(kept["id"], id, "{name}");
            // A new file has none to keep, and none is made up.
            let new = file(project.path(), &format!("new.{name}"));
            assert!((format.check)(&new, &text.to_string()).is_err(), "{name}");
        }
    }

    #[test]
    fn a_reference_to_no_file_and_a_taken_id_stop_the_write() {
        let project = project_with_the_examples();
        let format = format_of("blendspace");
        let at = at_example(project.path(), &format);
        let text = example(&format);

        // The same text for another file: it has the id of the first.
        let copy = file(project.path(), "copy.blendspace");
        let checked = (format.check)(&copy, &text.to_string()).unwrap();
        assert!(!checked.works());
        assert_eq!(checked.problems[0].at, "/id");
        assert!(checked.problems[0].message.contains(&at.relative));

        // Another id for a file that has one: a copy needs that, so it is said.
        let mut other = text.clone();
        other["id"] = json!("3d1f0a52-7c64-4e0b-9a58-1b6f2c9d7e11");
        let checked = (format.check)(&at, &other.to_string()).unwrap();
        assert!(checked.works());
        assert_eq!(checked.problems[0].level, ProblemLevel::Warning);
        assert_eq!(checked.problems[0].at, "/id");

        let mut other = text;
        other["samples"][1]["sequence"] = json!("3d1f0a52-7c64-4e0b-9a58-1b6f2c9d7e12");
        let checked = (format.check)(&at, &other.to_string()).unwrap();
        assert!(!checked.works());
        assert_eq!(checked.problems[0].at, "/samples/1/sequence");
        assert!(checked.problems[0].message.contains("does not exist"));
    }

    fn copy_all(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for entry in std::fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let to = to.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                copy_all(&entry.path(), &to);
            } else {
                std::fs::copy(entry.path(), to).unwrap();
            }
        }
    }

    fn files_in(folder: &Path, into: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                files_in(&path, into);
            } else {
                into.push(path);
            }
        }
    }

    #[test]
    fn every_file_of_the_shipped_examples_can_be_written_back() {
        let shipped = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples_assets/examples");
        let project = tempfile::tempdir().unwrap();
        copy_all(&shipped, &project.path().join("examples"));
        let mut paths = Vec::new();
        files_in(&project.path().join("examples"), &mut paths);

        let formats = formats("test");
        let mut read = std::collections::HashSet::new();
        for path in paths {
            let extension = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or_default();
            let Some(format) = formats.iter().find(|f| f.extension == extension) else {
                continue;
            };
            let relative = path.strip_prefix(project.path()).unwrap();
            let relative = relative.to_string_lossy().replace('\\', "/");
            let at = file(project.path(), &relative);
            let text = std::fs::read_to_string(&path).unwrap();
            let checked = (format.check)(&at, &text).unwrap_or_else(|e| panic!("{relative}: {e}"));
            let bad: Vec<_> = checked
                .problems
                .iter()
                .filter(|problem| problem.level != ProblemLevel::Note)
                .collect();
            assert!(bad.is_empty(), "{relative}: {bad:?}");
            let again = (format.check)(&at, &checked.text).unwrap();
            assert_eq!(again.text, checked.text, "{relative}");
            read.insert(extension.to_string());
        }
        assert_eq!(read.len(), formats.len(), "{read:?}");
    }

    #[test]
    fn a_fault_that_is_not_new_does_not_stop_a_write() {
        // Alone in a project: its skeleton is not there.
        let project = tempfile::tempdir().unwrap();
        let format = format_of("animseq");
        let at = file(project.path(), "Raise.animseq");
        let mut text = example(&format);
        let new = (format.check)(&at, &text.to_string()).unwrap();
        assert!(!new.works(), "a new reference to nothing is refused");

        std::fs::write(&at.path, text.to_string()).unwrap();
        text["name"] = json!("Raise It");
        let checked = (format.check)(&at, &text.to_string()).unwrap();
        assert!(checked.works(), "{:?}", checked.problems);
        assert_eq!(checked.problems[0].level, ProblemLevel::Warning);
        assert_eq!(checked.problems[0].at, "/skeleton");
        // Another skeleton that is not there is a new fault.
        text["skeleton"] = json!("3d1f0a52-7c64-4e0b-9a58-1b6f2c9d7e13");
        assert!(!(format.check)(&at, &text.to_string()).unwrap().works());
    }

    #[test]
    fn a_fault_of_another_asset_is_a_warning() {
        let project = project_with_the_examples();
        // The clip that the blend space plays has lost its skeleton.
        let clip = format_of("animseq");
        let mut broken = example(&clip);
        broken["skeleton"] = json!("3d1f0a52-7c64-4e0b-9a58-1b6f2c9d7e14");
        let path = at_example(project.path(), &clip).path;
        std::fs::write(path, broken.to_string()).unwrap();

        let format = format_of("blendspace");
        let new = file(project.path(), "new.blendspace");
        let mut text = example(&format);
        text["id"] = json!("3d1f0a52-7c64-4e0b-9a58-1b6f2c9d7e15");
        text.as_object_mut().unwrap().remove("skeleton");
        let checked = (format.check)(&new, &text.to_string()).unwrap();
        assert!(checked.works(), "{:?}", checked.problems);
        let missing = checked.problems.iter();
        let mut missing = missing.filter(|p| p.message.contains("does not exist"));
        assert_eq!(missing.next().unwrap().level, ProblemLevel::Warning);
    }
}
