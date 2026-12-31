//! What the studio needs from a headless document model.

use std::path::Path;

use skeletal_assets::diagnostics::Diagnostic;

use crate::anim_editors::document::SaveOutcome;

/// What the shell needs from any editor's model.
pub trait EditorModel {
    fn path(&self) -> &Path;
    fn kind(&self) -> &'static str;
    fn asset_id(&self) -> String;
    fn asset_text(&self) -> Vec<u8>;
    fn is_dirty(&self) -> bool;
    fn can_undo(&self) -> bool;
    fn can_redo(&self) -> bool;
    fn undo_label(&self) -> Option<String>;
    fn redo_label(&self) -> Option<String>;
    fn undo(&mut self) -> bool;
    fn redo(&mut self) -> bool;
    fn save(&mut self) -> anyhow::Result<SaveOutcome>;
    fn save_overwrite(&mut self) -> anyhow::Result<()>;
    fn reload(&mut self) -> Result<(), String>;
    fn changed_on_disk(&self) -> bool;
    /// Hold what `text` says instead, as one undo step.
    fn replace_text(&mut self, label: &str, text: &str) -> Result<(), String>;
    fn generation(&self) -> u64;
    /// The fields that replicate in shared editing.
    fn shared_fields() -> &'static [&'static str];
    fn shared_snapshot(&self) -> Option<serde_json::Value>;
    /// Take others' changes; `false` if nothing differs.
    fn apply_shared(&mut self, model: serde_json::Value) -> Result<bool, String>;
    /// What is selected, to tell apart inputs that follow the selection.
    fn selection_key(&self) -> String;
    fn validation(&self) -> Vec<Diagnostic>;
    fn clear_selection(&mut self);
    /// A drag ended: the next edit is its own undo step.
    fn end_gesture(&mut self);
    /// Whether a drag is changing the document.
    fn in_gesture(&self) -> bool;
    /// Register this document's history with the host so Undo/Redo and the Edit menu reach it.
    fn adopt_undo(&self, service: &plugin_editor_api::UndoService);
}

/// Implements [`EditorModel`] for a model with `doc` and `selection` fields
/// and a `validation()` method.
#[macro_export]
macro_rules! editor_model {
    ($model:ty, $kind:expr) => {
        $crate::editor_model!($model, $kind, |m| {
            $crate::anim_editors::document::AnimAsset::to_text(m.doc.value())
                .unwrap_or_default()
                .into_bytes()
        });
    };
    // With the file's bytes, for a document that is only part of its file.
    ($model:ty, $kind:expr, $bytes:expr) => {
        impl $crate::studio::model::EditorModel for $model {
            fn path(&self) -> &std::path::Path {
                self.doc.path()
            }
            fn kind(&self) -> &'static str {
                $kind
            }
            fn asset_id(&self) -> String {
                $crate::anim_editors::document::AnimAsset::asset_id(self.doc.value())
            }
            fn asset_text(&self) -> Vec<u8> {
                let bytes: fn(&$model) -> Vec<u8> = $bytes;
                bytes(self)
            }
            fn is_dirty(&self) -> bool {
                self.doc.is_dirty()
            }
            fn can_undo(&self) -> bool {
                self.doc.can_undo()
            }
            fn can_redo(&self) -> bool {
                self.doc.can_redo()
            }
            fn undo_label(&self) -> Option<String> {
                self.doc.undo_label()
            }
            fn redo_label(&self) -> Option<String> {
                self.doc.redo_label()
            }
            fn undo(&mut self) -> bool {
                self.doc.undo()
            }
            fn redo(&mut self) -> bool {
                self.doc.redo()
            }
            fn save(&mut self) -> anyhow::Result<$crate::anim_editors::document::SaveOutcome> {
                self.doc.save()
            }
            fn save_overwrite(&mut self) -> anyhow::Result<()> {
                self.doc.save_overwrite()
            }
            fn reload(&mut self) -> Result<(), String> {
                self.doc.reload()
            }
            fn changed_on_disk(&self) -> bool {
                self.doc.changed_on_disk()
            }
            fn replace_text(&mut self, label: &str, text: &str) -> Result<(), String> {
                self.doc.replace_text(label, text)
            }
            fn generation(&self) -> u64 {
                self.doc.generation()
            }
            fn shared_fields() -> &'static [&'static str] {
                fn of<A: $crate::anim_editors::document::AnimAsset>(
                    _: fn(&$model) -> &A,
                ) -> &'static [&'static str] {
                    A::SHARED_FIELDS
                }
                of(|model| model.doc.value())
            }
            fn shared_snapshot(&self) -> Option<serde_json::Value> {
                self.doc.shared_value()
            }
            fn apply_shared(&mut self, model: serde_json::Value) -> Result<bool, String> {
                self.doc.apply_shared(model)
            }
            fn selection_key(&self) -> String {
                format!("{:?}", self.selection)
            }
            fn validation(&self) -> Vec<skeletal_assets::diagnostics::Diagnostic> {
                <$model>::validation(self)
            }
            fn adopt_undo(&self, service: &plugin_editor_api::UndoService) {
                service.adopt(
                    &plugin_editor_api::DocumentId::for_path(self.doc.path()),
                    &self.doc.history(),
                );
            }
            fn in_gesture(&self) -> bool {
                self.doc.in_gesture()
            }
            fn end_gesture(&mut self) {
                self.doc.end_gesture();
            }
            fn clear_selection(&mut self) {
                self.selection = $crate::anim_editors::selection::AnimSelection::None;
            }
        }
    };
}

/// Text a field shows for a number.
pub fn fmt_f32(v: f32) -> String {
    let s = format!("{v:.4}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() || s == "-" {
        "0".into()
    } else {
        s.to_string()
    }
}

pub fn parse_f32(text: &str) -> Option<f32> {
    text.trim().parse::<f32>().ok().filter(|v| v.is_finite())
}
