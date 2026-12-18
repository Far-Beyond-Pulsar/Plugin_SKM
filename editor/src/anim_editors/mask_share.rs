//! Shared editing of a skeleton's named mask library. The editors that use it
//! save every library edit to the skeleton file at once, so the file is the
//! document: what others change is written into it.

use std::path::PathBuf;

use gpui::*;
use serde_json::{json, Value as Json};
use skeletal_assets::bone_mask::NamedBoneMask;
use ui::collab::{share_model, ModelShare, SharedModel};

use super::skeleton_masks;

/// Others changed the library.
pub struct MasksChanged;

/// The mask library of the skeleton an editor's asset uses.
pub struct MaskLibraryShare {
    root: PathBuf,
    skeleton: String,
    _share: ModelShare,
}

impl EventEmitter<MasksChanged> for MaskLibraryShare {}

/// The library as shared fields: a mask is its name.
fn to_shared(masks: &[NamedBoneMask]) -> Option<Json> {
    let mut masks = serde_json::to_value(masks).ok()?;
    for mask in masks.as_array_mut()? {
        let mask = mask.as_object_mut()?;
        let name = mask.get("name")?.clone();
        mask.insert("id".into(), name);
    }
    Some(json!({ "masks": masks }))
}

fn from_shared(mut model: Json) -> Result<Vec<NamedBoneMask>, String> {
    match model["masks"].take() {
        Json::Null => Ok(Vec::new()),
        masks => serde_json::from_value(masks).map_err(|e| e.to_string()),
    }
}

impl MaskLibraryShare {
    pub fn new(
        root: PathBuf,
        skeleton: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            root,
            skeleton,
            _share: share_model(&["masks/**"], window, cx),
        }
    }

    /// Whether this shares the library of `skeleton`.
    pub fn is_of(&self, skeleton: &str) -> bool {
        self.skeleton == skeleton
    }
}

impl SharedModel for MaskLibraryShare {
    fn shared_file(&self, _cx: &App) -> Option<PathBuf> {
        skeleton_masks::skeleton_path(&self.root, &self.skeleton)
    }

    fn shared_snapshot(&self, _cx: &App) -> Option<Json> {
        // `None`, not an empty library, while the file cannot be read.
        to_shared(&skeleton_masks::load(&self.root, &self.skeleton).ok()?.masks)
    }

    fn shared_apply(&mut self, model: Json, _window: &mut Window, cx: &mut Context<Self>) {
        let result = from_shared(model).and_then(|masks| {
            skeleton_masks::update(&self.root, &self.skeleton, |asset| {
                asset.masks = masks;
                Ok(())
            })
        });
        match result {
            Ok(_) => cx.emit(MasksChanged),
            Err(error) => log::warn!("bone masks: couldn't take a shared change: {error}"),
        }
    }
}

#[cfg(test)]
mod tests {
    // Named: `super::*` would bring in gpui's `test` macro.
    use super::{from_shared, json, to_shared, NamedBoneMask};

    #[test]
    fn masks_come_back_from_their_shared_value() {
        let masks = vec![NamedBoneMask {
            name: "Upper body".into(),
            spec: Default::default(),
        }];
        let value = to_shared(&masks).unwrap();
        assert_eq!(value["masks"][0]["id"], json!("Upper body"));
        assert_eq!(from_shared(value).unwrap(), masks);
    }
}
