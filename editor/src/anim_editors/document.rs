//! One open animation asset: the typed value, its undo history, and the
//! revision/conflict check that stops a save from overwriting an edit made
//! elsewhere.
//!
//! The session remembers a hash of the bytes it last read or wrote (its *base*).
//! Before writing it reads the file again; if the bytes differ from the base,
//! another tab, a tool or a source-control operation changed the file and the
//! save is refused with [`SaveOutcome::Conflict`] until the user reloads or
//! explicitly overwrites. Saves go through the store's atomic write.

use rust_i18n::t;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use skeletal_assets::anim_graph::AnimationGraphAsset;
use skeletal_assets::assets::{AnimSeqAsset, SkeletonAsset};
use skeletal_assets::blend_space::BlendSpaceAsset;
use skeletal_assets::ik_retarget::IkRetargetAsset;
use skeletal_assets::ik_rig::IkRigAsset;
use skeletal_assets::montage::AnimationMontageAsset;
use skeletal_assets::pose_db::PoseDbAsset;
use skeletal_assets::retarget::RetargetProfileAsset;

use super::store::DocStore;
use plugin_editor_api::undo::{lock, SharedHistory, UndoEntry};
use ui::collab::Change;

/// What every animation asset kind offers the editor.
pub trait AnimAsset: Clone + Send + serde::Serialize + 'static {
    /// The saved fields that replicate between people editing the file.
    const SHARED_FIELDS: &'static [&'static str];
    /// Parse and migrate. The flag is true when an id had to be assigned and
    /// the file should be written once so it stays stable.
    fn parse_text(text: &str) -> Result<(Self, bool), String>;
    fn to_text(&self) -> anyhow::Result<String>;
    fn asset_id(&self) -> String;
    fn asset_name(&self) -> String;
    fn set_asset_name(&mut self, name: String);
    /// The saved fields as shared editing and undo compare them. An asset whose
    /// list items have no id in the file gives them one here.
    fn shared_json(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or_default()
    }
}

/// One undoable change: the fields this person changed. Edits that share a key
/// and are not separated by [AnimDocument::end_gesture] are one step.
pub struct AnimEdit<A> {
    change: Change,
    kind: std::marker::PhantomData<fn() -> A>,
    label: String,
    key: Option<String>,
}

impl<A: Send + 'static> UndoEntry for AnimEdit<A> {
    fn label(&self) -> String {
        self.label.clone()
    }
    /// The earliest entry of a run takes the rest in, and undoes the whole run.
    fn merge(&mut self, next: &Self) -> bool {
        let same = self.key.is_some() && self.key == next.key;
        if same {
            self.change.merge(&next.change);
        }
        same
    }
}

/// A keyed edit under way. It becomes one undo entry when it ends, so a drag
/// over a long clip does not compare the whole document at every step.
struct Gesture<A> {
    before: A,
    label: String,
    key: String,
}

/// Undo or redo `change` on the document as it is now: fields others changed
/// since keep their values.
fn replay<A: AnimAsset>(value: &mut A, change: &Change, back: bool) {
    let now = value.shared_json();
    let next = if back {
        change.revert(&now)
    } else {
        change.redo(&now)
    };
    match A::parse_text(&next.to_string()) {
        Ok((replayed, _)) => *value = replayed,
        Err(error) => tracing::warn!("couldn't undo or redo: {error}"),
    }
}

/// FNV-1a: stable across runs, which a revision stamp should be.
pub fn content_hash(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SaveOutcome {
    Saved,
    /// The file on disk is not the one this document was based on.
    Conflict {
        disk_hash: u64,
    },
}

pub struct AnimDocument<A: AnimAsset> {
    path: PathBuf,
    value: A,
    history: SharedHistory<AnimEdit<A>>,
    store: Arc<dyn DocStore>,
    /// Hash of the bytes last read or written; `None` for a file that does not
    /// exist yet.
    base_hash: Option<u64>,
    gesture: Option<Gesture<A>>,
    /// Edits are part of a [`group`](Self::begin_group) and not recorded alone.
    grouped: bool,
    /// Bumped on every change to `value`, for views that cache derived data.
    generation: u64,
    /// Others' edits are not in the undo history, but are not saved either.
    remote_dirty: bool,
    /// Hashes of states the shared document has been through: a file holding
    /// one of them was saved by someone editing with us, not a conflict.
    shared_states: VecDeque<u64>,
}

/// How many shared states are remembered.
const SHARED_STATES: usize = 256;

impl<A: AnimAsset> AnimDocument<A> {
    /// Open `path`. A missing or empty file starts from `default_text` and is
    /// written once, so the new asset has its id on disk. A file that cannot be
    /// parsed is an error: it is shown, never overwritten.
    pub fn open(store: Arc<dyn DocStore>, path: &Path, default_text: &str) -> Result<Self, String> {
        let existing = store
            .read(path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let is_new = existing
            .as_ref()
            .map_or(true, |b| b.iter().all(u8::is_ascii_whitespace));
        let bytes = if is_new {
            default_text.as_bytes().to_vec()
        } else {
            existing.clone().unwrap_or_default()
        };
        let text = String::from_utf8(bytes.clone()).map_err(|_| {
            t!(
                "SkeletalEditor.Document.DisplayNotUTF8Text",
                display = path.display()
            )
            .to_string()
        })?;
        let (value, assigned) =
            A::parse_text(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut doc = Self {
            path: path.to_path_buf(),
            value,
            history: SharedHistory::default(),
            store,
            base_hash: if is_new {
                None
            } else {
                Some(content_hash(&bytes))
            },
            gesture: None,
            grouped: false,
            generation: 0,
            remote_dirty: false,
            shared_states: VecDeque::new(),
        };
        if is_new || assigned {
            doc.write_current()
                .map_err(|e| format!("{}: {e}", path.display()))?;
        }
        Ok(doc)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn value(&self) -> &A {
        &self.value
    }
    pub fn generation(&self) -> u64 {
        self.generation
    }
    pub fn is_dirty(&self) -> bool {
        self.remote_dirty || self.gesture.is_some() || lock(&self.history).is_dirty()
    }

    /// The document as shared editing sees it.
    pub fn shared_value(&self) -> Option<serde_json::Value> {
        Some(self.value.shared_json())
    }

    /// Take others' changes: no undo step. `false` if nothing differs.
    pub fn apply_shared(&mut self, model: serde_json::Value) -> Result<bool, String> {
        let before = self.shared_value();
        let (value, _) = A::parse_text(&model.to_string())?;
        if Some(value.shared_json()) == before {
            return Ok(false);
        }
        self.settle();
        self.remember_state();
        self.value = value;
        self.remember_state();
        self.generation += 1;
        self.remote_dirty = true;
        Ok(true)
    }

    fn value_hash(&self) -> Option<u64> {
        self.value
            .to_text()
            .ok()
            .map(|text| content_hash(text.as_bytes()))
    }

    fn remember_state(&mut self) {
        let Some(hash) = self.value_hash() else {
            return;
        };
        if self.shared_states.back() != Some(&hash) {
            self.shared_states.push_back(hash);
            if self.shared_states.len() > SHARED_STATES {
                self.shared_states.pop_front();
            }
        }
    }
    pub fn can_undo(&self) -> bool {
        self.gesture.is_some() || lock(&self.history).can_undo()
    }
    pub fn can_redo(&self) -> bool {
        self.gesture.is_none() && lock(&self.history).can_redo()
    }
    pub fn undo_label(&self) -> Option<String> {
        match &self.gesture {
            Some(gesture) => Some(gesture.label.clone()),
            None => lock(&self.history).undo_label(),
        }
    }
    pub fn redo_label(&self) -> Option<String> {
        lock(&self.history).redo_label()
    }

    /// The history the host registers under this document's id so the Edit
    /// menu and Undo/Redo keys reach it.
    pub fn history(&self) -> SharedHistory<AnimEdit<A>> {
        self.history.clone()
    }

    /// Keep the history the host already holds, when a document replaces the
    /// placeholder it was opened with.
    pub fn adopt_history(&mut self, history: SharedHistory<AnimEdit<A>>) {
        self.history = history;
    }

    /// Apply an edit. `change` returns whether it changed anything plus a
    /// result; a no-op leaves history and dirty state alone. `key` joins
    /// consecutive edits of one gesture into a single undo step.
    pub fn edit<R>(
        &mut self,
        label: &str,
        key: Option<&str>,
        change: impl FnOnce(&mut A) -> (bool, R),
    ) -> R {
        if self.grouped {
            let before = self.value.clone();
            let (changed, result) = change(&mut self.value);
            if changed {
                self.generation += 1;
            } else {
                self.value = before;
            }
            return result;
        }
        if self.gesture.as_ref().map(|g| g.key.as_str()) != key {
            self.settle();
        }
        let before = self.value.clone();
        let (changed, result) = change(&mut self.value);
        if changed {
            match key {
                Some(key) if self.gesture.is_none() => {
                    self.gesture = Some(Gesture {
                        before,
                        label: label.to_string(),
                        key: key.to_string(),
                    });
                }
                Some(_) => {}
                None => self.record(&before, label, None),
            }
            self.generation += 1;
        } else {
            self.value = before;
        }
        result
    }

    /// Start edits that undo as one. `None` inside another group, which then
    /// covers these too.
    pub fn begin_group(&mut self) -> Option<A> {
        if self.grouped {
            return None;
        }
        self.settle();
        self.grouped = true;
        Some(self.value.clone())
    }

    /// End the group `before` began: one undo step, or no change at all.
    pub fn end_group(&mut self, before: Option<A>, label: &str, keep: bool) {
        let Some(before) = before else { return };
        self.grouped = false;
        if !keep {
            self.value = before;
            self.generation += 1;
        } else if before.shared_json() != self.value.shared_json() {
            self.record(&before, label, None);
        }
    }

    fn record(&mut self, before: &A, label: &str, key: Option<String>) {
        lock(&self.history).push(AnimEdit {
            change: Change::between(&before.shared_json(), &self.value.shared_json()),
            kind: Default::default(),
            label: label.to_string(),
            key,
        });
    }

    /// Put the edit under way into the history.
    fn settle(&mut self) {
        if let Some(gesture) = self.gesture.take() {
            self.record(&gesture.before, &gesture.label, Some(gesture.key));
        }
    }

    /// Hold what `text` says instead, as one undo step. `Err` when it cannot
    /// be read, and nothing changed.
    pub fn replace_text(&mut self, label: &str, text: &str) -> Result<(), String> {
        let (value, _) = A::parse_text(text)?;
        self.edit(label, None, |held| {
            let changed = held.shared_json() != value.shared_json();
            *held = value;
            (changed, ())
        });
        Ok(())
    }

    /// Like [`edit`](Self::edit) for a change that always applies.
    pub fn apply(&mut self, label: &str, change: impl FnOnce(&mut A)) {
        self.edit(label, None, |a| {
            change(a);
            (true, ())
        });
    }

    /// Whether a keyed edit is under way.
    pub fn in_gesture(&self) -> bool {
        self.gesture.is_some()
    }

    /// The mouse or key driving a keyed edit was released.
    pub fn end_gesture(&mut self) {
        self.settle();
        lock(&self.history).seal();
    }

    pub fn undo(&mut self) -> bool {
        self.settle();
        let history = self.history.clone();
        let value = &mut self.value;
        let done = lock(&history).undo(|edit| {
            replay(value, &edit.change, true);
            true
        });
        if done.is_some() {
            self.generation += 1;
        }
        done.is_some()
    }

    pub fn redo(&mut self) -> bool {
        self.settle();
        let history = self.history.clone();
        let value = &mut self.value;
        let done = lock(&history).redo(|edit| {
            replay(value, &edit.change, false);
            true
        });
        if done.is_some() {
            self.generation += 1;
        }
        done.is_some()
    }

    fn write_current(&mut self) -> anyhow::Result<()> {
        self.settle();
        let text = self.value.to_text()?;
        self.store.write_atomic(&self.path, text.as_bytes())?;
        self.base_hash = Some(content_hash(text.as_bytes()));
        self.remote_dirty = false;
        lock(&self.history).mark_saved();
        Ok(())
    }

    fn disk_hash(&self) -> anyhow::Result<Option<u64>> {
        Ok(self.store.read(&self.path)?.map(|b| content_hash(&b)))
    }

    /// Whether a file holding `disk` was changed by someone else. What this
    /// document holds, or held while shared, is not someone else's change.
    fn is_foreign(&self, disk: u64) -> bool {
        Some(disk) != self.base_hash
            && !self.shared_states.contains(&disk)
            && Some(disk) != self.value_hash()
    }

    /// Whether the file changed since this document read or wrote it.
    pub fn changed_on_disk(&self) -> bool {
        match self.disk_hash() {
            Ok(Some(disk)) => self.is_foreign(disk),
            Ok(None) => self.base_hash.is_some(),
            Err(_) => false,
        }
    }

    /// Write the document unless the file changed underneath it.
    pub fn save(&mut self) -> anyhow::Result<SaveOutcome> {
        if let Some(disk) = self.disk_hash()? {
            if self.is_foreign(disk) {
                return Ok(SaveOutcome::Conflict { disk_hash: disk });
            }
        }
        self.write_current()?;
        Ok(SaveOutcome::Saved)
    }

    /// Write the document over whatever is on disk (the user chose "keep mine").
    pub fn save_overwrite(&mut self) -> anyhow::Result<()> {
        self.write_current()
    }

    /// Replace the document with the file's current content and clear history
    /// (the user chose "use theirs", or another tab saved).
    pub fn reload(&mut self) -> Result<(), String> {
        let bytes = self
            .store
            .read(&self.path)
            .map_err(|e| e.to_string())?
            .ok_or(t!("SkeletalEditor.Document.TheFileNoLongerExists").to_string())?;
        let text = String::from_utf8(bytes.clone())
            .map_err(|_| t!("SkeletalEditor.Document.NotUTF8Text").to_string())?;
        let (value, _) = A::parse_text(&text)?;
        self.value = value;
        self.gesture = None;
        self.base_hash = Some(content_hash(&bytes));
        self.remote_dirty = false;
        {
            let mut history = lock(&self.history);
            history.clear();
            history.mark_saved();
        }
        self.generation += 1;
        Ok(())
    }
}

macro_rules! migrating_asset {
    ($ty:ty, $($field:literal),+ $(,)?) => {
        impl AnimAsset for $ty {
            const SHARED_FIELDS: &'static [&'static str] = &["version", "id", "name", $($field),+];
            fn parse_text(text: &str) -> Result<(Self, bool), String> {
                <$ty>::parse_migrating(text)
                    .map(|(a, m)| (a, m.id_assigned))
                    .map_err(|e| e.to_string())
            }
            fn to_text(&self) -> anyhow::Result<String> {
                <$ty>::to_text(self)
            }
            fn asset_id(&self) -> String {
                self.id.as_str().to_string()
            }
            fn asset_name(&self) -> String {
                self.name.clone()
            }
            fn set_asset_name(&mut self, name: String) {
                self.name = name;
            }
        }
    };
}

macro_rules! plain_asset {
    ($ty:ty, $($field:literal),+ $(,)?) => {
        impl AnimAsset for $ty {
            const SHARED_FIELDS: &'static [&'static str] = &["version", "id", "name", $($field),+];
            fn parse_text(text: &str) -> Result<(Self, bool), String> {
                <$ty>::parse(text)
                    .map(|a| (a, false))
                    .map_err(|e| e.to_string())
            }
            fn to_text(&self) -> anyhow::Result<String> {
                <$ty>::to_text(self)
            }
            fn asset_id(&self) -> String {
                self.id.as_str().to_string()
            }
            fn asset_name(&self) -> String {
                self.name.clone()
            }
            fn set_asset_name(&mut self, name: String) {
                self.name = name;
            }
        }
    };
}

impl AnimAsset for AnimSeqAsset {
    const SHARED_FIELDS: &'static [&'static str] = &[
        "version",
        "id",
        "skeleton",
        "preview_mesh",
        "name",
        "duration",
        "fps",
        "tracks/**",
        "notifies/**",
        "notify_states/**",
        "notify_schemas/**",
        "curves/**",
        "root_motion/**",
    ];
    fn parse_text(text: &str) -> Result<(Self, bool), String> {
        Ok((Self::parse(text)?, Self::peek_id(text).is_none()))
    }
    fn to_text(&self) -> anyhow::Result<String> {
        Ok(serde_json::to_string_pretty(self)?)
    }
    fn asset_id(&self) -> String {
        self.id.as_str().to_string()
    }
    fn asset_name(&self) -> String {
        self.clip.name.clone()
    }
    fn set_asset_name(&mut self, name: String) {
        self.clip.name = name;
    }
    /// Tracks and keys have no id in the file. Give them one (the bone, the
    /// time), so two people keying different bones or times keep their keys.
    /// Reading ignores it.
    fn shared_json(&self) -> serde_json::Value {
        let mut value = serde_json::to_value(self).unwrap_or_default();
        let tracks = value.get_mut("tracks").and_then(|t| t.as_array_mut());
        for track in tracks
            .into_iter()
            .flatten()
            .filter_map(|t| t.as_object_mut())
        {
            let bone = track.get("bone_id").cloned().unwrap_or_default();
            track.insert("id".into(), bone);
            let keys = track.get_mut("keyframes").and_then(|k| k.as_array_mut());
            for key in keys.into_iter().flatten().filter_map(|k| k.as_object_mut()) {
                let time = key.get("time").map(|t| t.to_string()).unwrap_or_default();
                key.insert("id".into(), time.into());
            }
        }
        value
    }
}

impl AnimAsset for SkeletonAsset {
    const SHARED_FIELDS: &'static [&'static str] =
        &["id", "bones/**", "sockets/**", "preview_mesh", "masks/**"];
    fn parse_text(text: &str) -> Result<(Self, bool), String> {
        Ok((Self::parse(text)?, Self::peek_id(text).is_none()))
    }
    fn to_text(&self) -> anyhow::Result<String> {
        Ok(SkeletonAsset::to_text(self))
    }
    fn asset_id(&self) -> String {
        self.id.as_str().to_string()
    }
    fn asset_name(&self) -> String {
        t!("SkeletalEditor.Document.Skeleton").to_string()
    }
    fn set_asset_name(&mut self, _: String) {}
    /// A mask is its name, as in the other editors that share the library.
    fn shared_json(&self) -> serde_json::Value {
        let mut value = serde_json::to_value(self).unwrap_or_default();
        let masks = value.get_mut("masks").and_then(|m| m.as_array_mut());
        for mask in masks
            .into_iter()
            .flatten()
            .filter_map(|m| m.as_object_mut())
        {
            let name = mask.get("name").cloned().unwrap_or_default();
            mask.insert("id".into(), name);
        }
        value
    }
}

migrating_asset!(
    BlendSpaceAsset,
    "skeleton",
    "x_axis/**",
    "y_axis/**",
    "samples/**",
    "sync/**",
);
migrating_asset!(
    AnimationMontageAsset,
    "skeleton",
    "tracks/**",
    "sections/**",
    "blend_in/**",
    "blend_out/**",
    "blend_out_time",
    "group",
    "interrupt",
    "priority",
    "root_motion",
    "notifies/**",
    "notify_states/**",
    "notify_schemas/**",
);
migrating_asset!(
    AnimationGraphAsset,
    "skeleton",
    "parameters/**",
    "main/**",
    "subgraphs/**",
);
plain_asset!(
    RetargetProfileAsset,
    "source_skeleton",
    "target_skeleton",
    "source_rig",
    "target_rig",
    "chain_map/**",
    "bone_map/**",
    "source_pose/**",
    "target_pose/**",
    "root/**",
);
plain_asset!(
    IkRigAsset,
    "skeleton",
    "retarget_root",
    "chains/**",
    "goals/**",
    "solvers/**",
    "joint_limits/**",
);
plain_asset!(
    IkRetargetAsset,
    "source_rig",
    "target_rig",
    "chains/**",
    "source_pose/**",
    "target_pose/**",
    "root/**",
);
plain_asset!(
    PoseDbAsset,
    "skeleton",
    "sources/**",
    "channels/**",
    "sampling/**",
    "search/**",
);

#[cfg(test)]
mod tests {
    use super::super::store::MemStore;
    use super::*;

    fn open(store: &MemStore) -> AnimDocument<BlendSpaceAsset> {
        AnimDocument::open(
            Arc::new(store.clone()),
            Path::new("a.blendspace"),
            &BlendSpaceAsset::default().to_text().unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn new_files_are_written_once_with_their_id() {
        let store = MemStore::default();
        let doc = open(&store);
        let text = store.text("a.blendspace").expect("written on open");
        assert!(text.contains(&doc.value().asset_id()));
        assert!(!doc.is_dirty());
    }

    #[test]
    fn edit_undo_redo_save_and_reopen_round_trip() {
        let store = MemStore::default();
        let mut doc = open(&store);
        doc.apply("rename", |a| a.name = "Locomotion".into());
        assert!(doc.is_dirty());
        assert_eq!(doc.save().unwrap(), SaveOutcome::Saved);
        assert!(!doc.is_dirty());
        assert!(doc.undo() && doc.is_dirty());
        assert!(doc.redo() && !doc.is_dirty());
        let reopened = open(&store);
        assert_eq!(reopened.value().name, "Locomotion");
        assert_eq!(reopened.value().asset_id(), doc.value().asset_id());
    }

    #[test]
    fn keyed_edits_are_one_undo_step_until_the_gesture_ends() {
        let store = MemStore::default();
        let mut doc = open(&store);
        for i in 1..=4 {
            doc.edit("drag", Some("drag"), |a| {
                a.name = format!("v{i}");
                (true, ())
            });
        }
        doc.end_gesture();
        doc.edit("drag", Some("drag"), |a| {
            a.name = "after".into();
            (true, ())
        });
        assert!(doc.undo());
        assert_eq!(
            doc.value().name,
            "v4",
            "the sealed gesture is a separate step"
        );
        assert!(doc.undo());
        assert_eq!(
            doc.value().name,
            "New Blend Space",
            "four drags undo at once"
        );
        assert!(!doc.can_undo() && doc.can_redo());
    }

    #[test]
    fn a_text_replaces_the_document_as_one_undo_step() {
        let store = MemStore::default();
        let example = |name: &str| {
            let text = skeletal_assets::anim_graph::authoring::describe();
            let text: serde_json::Value = serde_json::from_str(&text).unwrap();
            let mut file = text["example"].clone();
            file["name"] = name.into();
            let made = skeletal_assets::anim_graph::authoring::read(&file.to_string());
            made.unwrap().text
        };
        store.put(
            "a.animgraph",
            &AnimationGraphAsset::default().to_text().unwrap(),
        );
        let path = Path::new("a.animgraph");
        let mut doc =
            AnimDocument::<AnimationGraphAsset>::open(Arc::new(store.clone()), path, "").unwrap();
        let before = doc.value().to_text().unwrap();

        let two_states = example("Two States");
        doc.replace_text("assistant", &two_states).unwrap();
        assert_eq!(doc.value().to_text().unwrap(), two_states);
        assert!(doc.is_dirty());
        assert_eq!(doc.save().unwrap(), SaveOutcome::Saved);
        assert_eq!(store.text("a.animgraph").as_deref(), Some(&*two_states));

        assert!(doc.undo());
        assert_eq!(doc.value().to_text().unwrap(), before);
        assert!(!doc.can_undo(), "it was one step");
        assert!(doc.redo());
        assert_eq!(doc.value().to_text().unwrap(), two_states);

        let generation = doc.generation();
        assert!(doc.replace_text("assistant", "{ nope").is_err());
        assert_eq!(doc.generation(), generation, "nothing changed");
    }

    #[test]
    fn the_host_undo_service_can_adopt_the_documents_history() {
        use plugin_editor_api::undo::{DocumentId, UndoService};
        let store = MemStore::default();
        let mut doc = open(&store);
        let service = UndoService::new();
        let id = DocumentId::for_path(doc.path());
        assert!(service.adopt(&id, &doc.history()));
        doc.apply("rename", |a| a.name = "X".into());
        let view = service.view(&id).expect("registered");
        assert!(view.can_undo() && view.is_dirty());
        assert_eq!(view.undo_label().as_deref(), Some("rename"));
        doc.save().unwrap();
        assert!(!view.is_dirty(), "a save is visible to the host");
    }

    #[test]
    fn undo_keeps_what_others_changed() {
        let store = MemStore::default();
        let mut doc = open(&store);
        let was = doc.value().name.clone();
        doc.apply("rename", |a| a.name = "Mine".into());
        // Someone else then renames an axis.
        let mut theirs = doc.shared_value().unwrap();
        theirs["x_axis"]["name"] = serde_json::json!("theirs");
        assert!(doc.apply_shared(theirs).unwrap());
        assert!(doc.undo());
        assert_eq!(doc.value().name, was);
        assert_eq!(doc.shared_value().unwrap()["x_axis"]["name"], "theirs");
        assert!(doc.redo());
        assert_eq!(doc.value().name, "Mine");
        assert_eq!(doc.shared_value().unwrap()["x_axis"]["name"], "theirs");
    }

    #[test]
    fn a_no_op_edit_is_not_an_edit() {
        let store = MemStore::default();
        let mut doc = open(&store);
        doc.edit("nothing", None, |_| (false, ()));
        assert!(!doc.is_dirty() && !doc.can_undo());
    }

    #[test]
    fn save_refuses_to_overwrite_an_edit_made_by_another_tab() {
        let store = MemStore::default();
        let mut first = open(&store);
        let mut second = open(&store);
        first.apply("rename", |a| a.name = "From tab one".into());
        assert_eq!(first.save().unwrap(), SaveOutcome::Saved);
        assert!(second.changed_on_disk());
        second.apply("rename", |a| a.name = "From tab two".into());
        assert!(matches!(
            second.save().unwrap(),
            SaveOutcome::Conflict { .. }
        ));
        assert!(
            store.text("a.blendspace").unwrap().contains("From tab one"),
            "the other tab's edit is intact"
        );
        second.save_overwrite().unwrap();
        assert!(store.text("a.blendspace").unwrap().contains("From tab two"));
        first.reload().unwrap();
        assert_eq!(first.value().name, "From tab two");
        assert!(!first.is_dirty() && !first.can_undo());
    }

    #[test]
    fn an_unreadable_file_is_an_error_and_is_left_alone() {
        let store = MemStore::default();
        store.put("a.blendspace", "{ not json");
        let result = AnimDocument::<BlendSpaceAsset>::open(
            Arc::new(store.clone()),
            Path::new("a.blendspace"),
            "",
        );
        assert!(result.is_err());
        assert_eq!(store.text("a.blendspace").unwrap(), "{ not json");
    }

    #[test]
    fn others_edits_apply_without_undo_and_their_save_is_no_conflict() {
        let store = MemStore::default();
        let mut mine = open(&store);
        let mut theirs = open(&store);
        theirs.apply("rename", |a| a.name = "Shared".into());
        let value = theirs.shared_value().unwrap();
        assert!(mine.apply_shared(value.clone()).unwrap());
        assert!(mine.is_dirty() && !mine.can_undo());
        assert_eq!(mine.shared_value().unwrap(), value);
        assert_eq!(theirs.save().unwrap(), SaveOutcome::Saved);
        assert!(!mine.changed_on_disk());
        assert_eq!(mine.save().unwrap(), SaveOutcome::Saved);
        assert!(!mine.is_dirty());
    }

    #[test]
    fn every_saved_field_of_a_default_asset_is_shared() {
        fn check<A: AnimAsset + Default>() {
            let value = serde_json::to_value(A::default()).unwrap();
            for key in value.as_object().unwrap().keys() {
                assert!(
                    A::SHARED_FIELDS
                        .iter()
                        .any(|f| f.trim_end_matches("/**") == key),
                    "{key} is not shared"
                );
            }
        }
        check::<BlendSpaceAsset>();
        check::<AnimationMontageAsset>();
        check::<AnimationGraphAsset>();
    }
}
