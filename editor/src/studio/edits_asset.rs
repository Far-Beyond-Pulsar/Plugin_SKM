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
        save_failed: this.shell().save_failed.clone(),
    }
}

/// Hold `text` as one undo step and save it, as the editor's Save does.
pub fn replace<E: Studio>(this: &mut E, text: &str, cx: &mut Context<E>) -> Result<(), String> {
    if this.model().changed_on_disk() {
        this.shell_mut().external_change = true;
        cx.notify();
        return Err(t!("SkeletalEditor.Shell.ThisFileChangedOnDiskKeep").to_string());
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
