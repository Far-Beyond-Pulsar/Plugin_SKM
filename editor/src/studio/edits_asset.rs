//! An open editor's file, as the assistant's asset tools read and replace it
//! ([`plugin_editor_api::EditsAsset`]).

use gpui::{AppContext as _, Context};
use plugin_editor_api::OpenAssetState;
use rust_i18n::t;

use super::model::EditorModel;
use super::shell::{finish_save, Studio, Unloaded};

pub fn state<E: Studio>(this: &E) -> OpenAssetState {
    match this.unloaded() {
        Some(Unloaded::Reading(_)) => return OpenAssetState::Reading,
        Some(Unloaded::Failed(why)) => return OpenAssetState::Unreadable(why.clone()),
        None => {}
    }
    let model = this.model();
    OpenAssetState::Ready {
        text: String::from_utf8_lossy(&model.asset_text()).into_owned(),
        saved: !model.is_dirty(),
        save_failed: this.shell().save_failed.as_deref().map(within_a_sentence),
    }
}

/// `why` without its full stop: the asset tools put it in a sentence of theirs.
fn within_a_sentence(why: &str) -> String {
    why.trim_end_matches(['.', '\u{3002}']).to_owned()
}

/// Hold `text` as one undo step and save it, as the editor's Save does.
pub fn replace<E: Studio>(this: &mut E, text: &str, cx: &mut Context<E>) -> Result<(), String> {
    if this.model().changed_on_disk() {
        this.shell_mut().external_change = true;
        cx.notify();
        let why = t!("SkeletalEditor.Shell.ThisFileChangedOnDiskKeep");
        return Err(within_a_sentence(&why));
    }
    let label = t!("SkeletalEditor.Shell.AssistantEdit");
    this.model_mut().replace_text(&label, text)?;
    let outcome = this.model_mut().save();
    finish_save(this, outcome);
    cx.notify();
    // What the editor builds from its model needs the window, which this call
    // comes without.
    if let Some(window) = this.shell().window {
        let editor = cx.weak_entity();
        cx.defer(move |cx| {
            let _ = cx.update_window(window, |_, window, cx| {
                let _ = editor.update(cx, |this, cx| {
                    this.after_remote(window, cx);
                    cx.notify();
                });
            });
        });
    }
    Ok(())
}

/// Implements [`plugin_editor_api::EditsAsset`] for a [`Studio`] whose model is
/// the whole of its file.
#[macro_export]
macro_rules! edits_asset {
    ($view:ty) => {
        impl plugin_editor_api::EditsAsset for $view {
            fn asset_path(&self) -> Option<&std::path::Path> {
                let model = $crate::studio::shell::Studio::model(self);
                Some($crate::studio::model::EditorModel::path(model))
            }
            fn asset_state(&self, _cx: &gpui::App) -> plugin_editor_api::OpenAssetState {
                $crate::studio::edits_asset::state(self)
            }
            fn replace_asset(
                &mut self,
                text: &str,
                cx: &mut gpui::Context<Self>,
            ) -> Result<(), String> {
                $crate::studio::edits_asset::replace(self, text, cx)
            }
        }
    };
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use gpui::{
        div, AnyElement, AppContext as _, Context, Empty, Entity, IntoElement as _, TestAppContext,
        Window,
    };
    use plugin_editor_api::{EditsAsset as _, OpenAssetState, UndoService};
    use rust_i18n::t;
    use skeletal_assets::blend_space::BlendSpaceAsset;
    use ui::IconName;

    use crate::anim_editors::blend_space_model::BlendSpaceModel;
    use crate::anim_editors::store::{DocStore, FsStore};
    use crate::studio::model::EditorModel as _;
    use crate::studio::shell::{finish_save, Kind, Shell, Studio, Unloaded};
    use crate::studio_panel;

    /// The project's files, on a disk that can be made to fail.
    #[derive(Default)]
    struct Disk {
        refuses_reads: AtomicBool,
        refuses_writes: AtomicBool,
        /// What another program writes right after the next read.
        written_next: Mutex<Option<String>>,
    }

    impl DocStore for Disk {
        fn read(&self, path: &Path) -> anyhow::Result<Option<Vec<u8>>> {
            anyhow::ensure!(!self.refuses_reads.load(Ordering::SeqCst), "cannot read");
            let held = FsStore.read(path);
            if let Some(text) = self.written_next.lock().unwrap().take() {
                std::fs::write(path, text)?;
            }
            held
        }
        fn write_atomic(&self, path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
            anyhow::ensure!(!self.refuses_writes.load(Ordering::SeqCst), "disk is full");
            FsStore.write_atomic(path, bytes)
        }
    }

    /// The least that is an editor of the studio.
    struct TestEditor {
        model: BlendSpaceModel,
        shell: Shell<Self>,
        unloaded: Option<Unloaded>,
        /// How often what is built from the model was built again.
        refreshed: usize,
    }

    studio_panel!(TestEditor, "test-editor");
    edits_asset!(TestEditor);

    impl Studio for TestEditor {
        type Model = BlendSpaceModel;
        const KIND: Kind = Kind {
            title: "Test",
            icon: IconName::Keyframes,
            left: "Left",
            center: "Center",
            bottom: None,
            assets: false,
        };

        fn unloaded(&self) -> Option<&Unloaded> {
            self.unloaded.as_ref()
        }
        fn model(&self) -> &BlendSpaceModel {
            &self.model
        }
        fn model_mut(&mut self) -> &mut BlendSpaceModel {
            &mut self.model
        }
        fn shell(&self) -> &Shell<Self> {
            &self.shell
        }
        fn shell_mut(&mut self) -> &mut Shell<Self> {
            &mut self.shell
        }
        fn left(&mut self, _: &mut Window, _: &mut Context<Self>) -> AnyElement {
            div().into_any_element()
        }
        fn center(&mut self, _: &mut Window, _: &mut Context<Self>) -> AnyElement {
            div().into_any_element()
        }
        fn right(&mut self, _: &mut Window, _: &mut Context<Self>) -> AnyElement {
            div().into_any_element()
        }
        fn hints(&self) -> Vec<(&'static str, &'static str)> {
            Vec::new()
        }
        fn after_change(&mut self, _: &mut Window, _: &mut Context<Self>) {
            self.refreshed += 1;
        }
    }

    /// A project with one blend space, open in an editor that saved the edit of
    /// a person: it is called "Mine", and was "First" before.
    struct Opened {
        editor: Entity<TestEditor>,
        disk: Arc<Disk>,
        path: PathBuf,
        asset: BlendSpaceAsset,
        _project: tempfile::TempDir,
    }

    impl Opened {
        fn new(cx: &mut TestAppContext) -> Self {
            let project = tempfile::tempdir().unwrap();
            std::fs::write(project.path().join("Pulsar.toml"), "").unwrap();
            let path = project.path().join("walk.blendspace");
            let asset = BlendSpaceAsset::default();
            std::fs::write(&path, named(&asset, "First")).unwrap();

            let disk = Arc::new(Disk::default());
            let mut model = BlendSpaceModel::open(disk.clone(), &path, "").unwrap();
            model
                .replace_text("Rename", &named(&asset, "Mine"))
                .unwrap();
            model.save().unwrap();
            let editor = cx.update(|cx| {
                cx.new(|cx| {
                    let editor = TestEditor {
                        model,
                        shell: Shell::new(&path, cx),
                        unloaded: None,
                        refreshed: 0,
                    };
                    editor.adopt_undo(&UndoService::new());
                    editor
                })
            });
            let opened = Self {
                editor,
                disk,
                path,
                asset,
                _project: project,
            };
            opened.assert_holds("Mine", cx);
            assert_eq!(opened.state(cx), (true, None));
            opened.assert_on_disk("Mine");
            opened
        }

        fn text(&self, name: &str) -> String {
            named(&self.asset, name)
        }

        /// What the asset tools ask of the editor.
        fn replace(&self, name: &str, cx: &mut TestAppContext) -> Result<(), String> {
            let text = self.text(name);
            self.editor
                .update(cx, |editor, cx| editor.replace_asset(&text, cx))
        }

        /// Whether it says that it is saved, and why a save failed.
        fn state(&self, cx: &mut TestAppContext) -> (bool, Option<String>) {
            match self
                .editor
                .read_with(cx, |editor, cx| editor.asset_state(cx))
            {
                OpenAssetState::Ready {
                    saved, save_failed, ..
                } => (saved, save_failed),
                _ => panic!("the file is open"),
            }
        }

        #[track_caller]
        fn assert_holds(&self, name: &str, cx: &mut TestAppContext) {
            match self
                .editor
                .read_with(cx, |editor, cx| editor.asset_state(cx))
            {
                OpenAssetState::Ready { text, .. } => assert_eq!(text, self.text(name)),
                _ => panic!("the file is open"),
            }
        }

        #[track_caller]
        fn assert_on_disk(&self, name: &str) {
            let held = std::fs::read_to_string(&self.path).unwrap();
            assert_eq!(held, self.text(name));
        }

        fn undo(&self, cx: &mut TestAppContext) -> bool {
            self.editor.update(cx, |editor, _| editor.model.undo())
        }

        /// What the editor's Save does.
        fn save(&self, cx: &mut TestAppContext) {
            self.editor.update(cx, |editor, _| {
                let outcome = editor.model.save();
                finish_save(editor, outcome);
            });
        }

        fn says_changed_on_disk(&self, cx: &mut TestAppContext) -> bool {
            self.editor
                .read_with(cx, |editor, _| editor.shell.external_change)
        }
    }

    fn named(asset: &BlendSpaceAsset, name: &str) -> String {
        let mut asset = asset.clone();
        asset.name = name.to_owned();
        asset.to_text().unwrap()
    }

    #[track_caller]
    fn assert_fits_in_a_sentence(why: &str) {
        assert!(
            !why.is_empty() && !why.ends_with(['.', '\u{3002}']),
            "{why}"
        );
    }

    #[track_caller]
    fn assert_says_changed_on_disk(why: &str) {
        let full = t!("SkeletalEditor.Shell.ThisFileChangedOnDiskKeep");
        assert!(full.starts_with(why), "{why}");
        assert_fits_in_a_sentence(why);
    }

    #[gpui::test]
    fn a_replacement_is_saved_and_is_one_undo_step(cx: &mut TestAppContext) {
        let opened = Opened::new(cx);
        opened.replace("Assistant", cx).unwrap();
        opened.assert_holds("Assistant", cx);
        opened.assert_on_disk("Assistant");
        assert_eq!(opened.state(cx), (true, None));

        assert!(opened.undo(cx));
        opened.assert_holds("Mine", cx);
        assert_eq!(opened.state(cx), (false, None));
        assert!(opened.undo(cx));
        opened.assert_holds("First", cx);
    }

    #[gpui::test]
    fn a_file_that_changed_on_disk_is_not_replaced(cx: &mut TestAppContext) {
        let opened = Opened::new(cx);
        std::fs::write(&opened.path, opened.text("Other program")).unwrap();

        let why = opened.replace("Assistant", cx).unwrap_err();
        assert_says_changed_on_disk(&why);
        // Neither version is lost, and the editor asks which one to keep.
        opened.assert_on_disk("Other program");
        opened.assert_holds("Mine", cx);
        assert!(opened.says_changed_on_disk(cx));
        // The refused text is no step to undo.
        assert!(opened.undo(cx));
        opened.assert_holds("First", cx);
    }

    #[gpui::test]
    fn unsaved_edits_and_a_changed_file_are_both_kept(cx: &mut TestAppContext) {
        let opened = Opened::new(cx);
        let unsaved = opened.text("Unsaved");
        opened.editor.update(cx, |editor, _| {
            editor.model.replace_text("Rename", &unsaved).unwrap()
        });
        std::fs::write(&opened.path, opened.text("Other program")).unwrap();
        // The tools write nothing while it says this.
        assert_eq!(opened.state(cx), (false, None));

        let why = opened.replace("Assistant", cx).unwrap_err();
        assert_says_changed_on_disk(&why);
        opened.assert_on_disk("Other program");
        opened.assert_holds("Unsaved", cx);
        assert_eq!(opened.state(cx), (false, None));
        assert!(opened.undo(cx));
        opened.assert_holds("Mine", cx);
    }

    #[gpui::test]
    fn a_deleted_file_is_not_made_again(cx: &mut TestAppContext) {
        let opened = Opened::new(cx);
        std::fs::remove_file(&opened.path).unwrap();

        let why = opened.replace("Assistant", cx).unwrap_err();
        assert_says_changed_on_disk(&why);
        assert!(!opened.path.exists());
        opened.assert_holds("Mine", cx);
        assert!(opened.says_changed_on_disk(cx));
    }

    #[gpui::test]
    fn a_file_that_changes_just_before_the_save_is_not_written_over(cx: &mut TestAppContext) {
        let opened = Opened::new(cx);
        // The first look at the file still finds what the editor saved.
        *opened.disk.written_next.lock().unwrap() = Some(opened.text("Other program"));

        opened.replace("Assistant", cx).unwrap();
        opened.assert_on_disk("Other program");
        opened.assert_holds("Assistant", cx);
        assert!(opened.says_changed_on_disk(cx));
        let (saved, why) = opened.state(cx);
        assert!(!saved);
        assert_says_changed_on_disk(&why.expect("it says why it is not saved"));

        assert!(opened.undo(cx));
        opened.assert_holds("Mine", cx);
        opened.assert_on_disk("Other program");
    }

    #[gpui::test]
    fn a_save_that_fails_is_told_and_loses_nothing(cx: &mut TestAppContext) {
        let opened = Opened::new(cx);
        let window = cx.add_window(|_, _| Empty);
        opened
            .editor
            .update(cx, |editor, _| editor.shell.window = Some(window.into()));
        opened.disk.refuses_writes.store(true, Ordering::SeqCst);

        opened.replace("Assistant", cx).unwrap();
        cx.run_until_parked();
        opened.assert_on_disk("Mine");
        // It holds the new text and shows it, though it is not saved.
        opened.assert_holds("Assistant", cx);
        let refreshed = opened.editor.read_with(cx, |editor, _| editor.refreshed);
        assert_eq!(refreshed, 1);
        let (saved, why) = opened.state(cx);
        assert!(!saved);
        let why = why.expect("it says why it is not saved");
        assert!(why.contains("disk is full"), "{why}");
        assert_fits_in_a_sentence(&why);

        assert!(opened.undo(cx));
        opened.assert_holds("Mine", cx);
        assert!(opened.undo(cx));
        opened.assert_holds("First", cx);
    }

    #[gpui::test]
    fn a_failed_save_can_be_done_again(cx: &mut TestAppContext) {
        let opened = Opened::new(cx);
        opened.disk.refuses_writes.store(true, Ordering::SeqCst);
        opened.replace("Assistant", cx).unwrap();
        assert!(!opened.state(cx).0);

        opened.disk.refuses_writes.store(false, Ordering::SeqCst);
        opened.save(cx);
        opened.assert_on_disk("Assistant");
        assert_eq!(opened.state(cx), (true, None));
    }

    #[gpui::test]
    fn a_file_that_cannot_be_compared_is_not_written_over(cx: &mut TestAppContext) {
        let opened = Opened::new(cx);
        std::fs::write(&opened.path, opened.text("Other program")).unwrap();
        opened.disk.refuses_reads.store(true, Ordering::SeqCst);

        opened.replace("Assistant", cx).unwrap();
        opened.assert_on_disk("Other program");
        let (saved, why) = opened.state(cx);
        assert!(!saved);
        let why = why.expect("it says why it is not saved");
        assert!(why.contains("cannot read"), "{why}");
        assert!(opened.undo(cx));
        opened.assert_holds("Mine", cx);
    }

    #[gpui::test]
    fn a_text_that_cannot_be_read_changes_nothing(cx: &mut TestAppContext) {
        let opened = Opened::new(cx);
        let refused = opened
            .editor
            .update(cx, |editor, cx| editor.replace_asset("{ not JSON", cx));
        assert!(refused.is_err());
        opened.assert_on_disk("Mine");
        opened.assert_holds("Mine", cx);
        assert_eq!(opened.state(cx), (true, None));
    }

    #[gpui::test]
    fn a_file_that_is_not_in_the_editor_says_so(cx: &mut TestAppContext) {
        let opened = Opened::new(cx);
        let state = |unloaded, cx: &mut TestAppContext| {
            opened.editor.update(cx, |editor, cx| {
                editor.unloaded = Some(unloaded);
                editor.asset_state(cx)
            })
        };
        let reading = state(Unloaded::Reading("Reading"), cx);
        assert!(matches!(reading, OpenAssetState::Reading));
        match state(Unloaded::Failed("it is damaged".to_owned()), cx) {
            OpenAssetState::Unreadable(why) => assert_eq!(why, "it is damaged"),
            _ => panic!("the file could not be read"),
        }
    }
}
