//! Shared editing of a skeleton, sequence or skeletal mesh: the saved fields of
//! the panel's asset, as JSON.

use std::path::PathBuf;
use std::sync::Arc;

use gpui::*;
use serde_json::{json, Value as Json};
use ui::collab::SharedModel;

use super::panel::{EditorMode, SkeletalAnimEditorPanel};
use crate::core::assets::{self, AnimSeqAsset, SkeletonAsset};
use crate::core::skmesh::MaterialSlot;
use crate::core::{AnimSequenceId, SkeletalMeshId, SkeletonId};

/// What replicates for each kind of asset the panel edits.
pub(super) fn shared_fields(mode: EditorMode) -> &'static [&'static str] {
    match mode {
        EditorMode::Skeleton => &["id", "bones/**", "sockets/**", "preview_mesh"],
        EditorMode::Sequence => &[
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
        ],
        EditorMode::Mesh => &["skeleton", "material_slots/**"],
    }
}

/// Tracks and keys have no id in the file. Give them one (the bone, the time),
/// so two people keying different bones or times both keep their keys.
fn add_key_ids(value: &mut Json) {
    let Some(tracks) = value.get_mut("tracks").and_then(Json::as_array_mut) else {
        return;
    };
    for track in tracks {
        let bone = track.get("bone_id").cloned().unwrap_or(Json::Null);
        if let Some(keys) = track.get_mut("keyframes").and_then(Json::as_array_mut) {
            for key in keys {
                let time = key.get("time").map(Json::to_string).unwrap_or_default();
                if let Some(key) = key.as_object_mut() {
                    key.insert("id".into(), json!(time));
                }
            }
        }
        if let Some(track) = track.as_object_mut() {
            track.insert("id".into(), bone);
        }
    }
}

fn remove_ids(items: &mut Json) {
    for item in items.as_array_mut().into_iter().flatten() {
        if let Some(item) = item.as_object_mut() {
            item.remove("id");
        }
    }
}

fn remove_key_ids(value: &mut Json) {
    let Some(tracks) = value.get_mut("tracks") else {
        return;
    };
    for track in tracks.as_array_mut().into_iter().flatten() {
        if let Some(keys) = track.get_mut("keyframes") {
            remove_ids(keys);
        }
    }
    remove_ids(tracks);
}

impl SkeletalAnimEditorPanel {
    fn shared_value(&self) -> Option<Json> {
        match self.mode {
            EditorMode::Skeleton => serde_json::to_value(SkeletonAsset {
                version: assets::FORMAT_VERSION,
                id: self.asset_id.clone()?,
                bones: self.skeleton.bones.clone(),
                sockets: self.sockets.clone(),
                preview_mesh: self.preview_mesh_ref.clone(),
                masks: Vec::new(),
            })
            .ok(),
            EditorMode::Sequence => {
                let mut asset =
                    AnimSeqAsset::new(self.skeleton_ref.clone(), self.animation.clone())
                        .with_preview_mesh(self.preview_mesh_ref.clone());
                asset.features = self.animation_features.clone();
                asset.id = self.animation_id.clone()?;
                let mut value = serde_json::to_value(&asset).ok()?;
                add_key_ids(&mut value);
                Some(value)
            }
            EditorMode::Mesh => {
                let mesh = self.mesh.as_deref()?;
                let slots = serde_json::to_value(&mesh.material_slots).ok()?;
                Some(json!({ "skeleton": self.skeleton_ref, "material_slots": slots }))
            }
        }
    }

    fn apply_shared_skeleton(
        &mut self,
        model: Json,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let asset = SkeletonAsset::parse(&model.to_string()).map_err(|e| e.to_string())?;
        self.asset_id = Some(asset.id.clone());
        self.skeleton = asset.skeleton();
        self.sockets = asset.sockets.clone();
        self.take_shared_preview(asset.preview_mesh.clone(), cx);
        self.selected_bone = self
            .selected_bone
            .take()
            .filter(|id| self.skeleton.bone(id).is_some());
        self.selected_socket = self
            .selected_socket
            .take()
            .filter(|id| self.sockets.get(id).is_some());
        self.hierarchy_revision += 1;
        self.hierarchy_changed(true, window, cx);
        Ok(())
    }

    fn apply_shared_sequence(
        &mut self,
        mut model: Json,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        remove_key_ids(&mut model);
        // The newest version reads whatever features others have added.
        model["version"] = json!(assets::FORMAT_VERSION);
        let mut asset = AnimSeqAsset::parse(&model.to_string()).map_err(|e| e.to_string())?;
        for track in &mut asset.clip.tracks {
            track.keyframes.sort_by(|a, b| a.time.total_cmp(&b.time));
        }
        asset
            .features
            .notifies
            .sort_by(|a, b| a.time.total_cmp(&b.time));

        let frames = |duration: f32, fps: f32| (duration * fps).round().max(0.0) as i32;
        let was = frames(self.animation.duration, self.animation.fps);
        if self.play_range.1 == was {
            self.play_range.1 = frames(asset.clip.duration, asset.clip.fps);
        }
        self.animation_id = Some::<AnimSequenceId>(asset.id.clone());
        self.animation = asset.clip;
        self.animation_features = asset.features;
        self.take_shared_skeleton_ref(asset.skeleton, cx);
        self.take_shared_preview(asset.preview_mesh, cx);
        self.selected_notify = self.selected_notify.take().filter(|id| self.has_marker(id));
        // Keys are selected by index, which others' keys may have moved.
        self.resync_selected_keyframe();
        self.is_dirty = true;
        self.refresh_issues();
        self.sync_transform_inputs(window, cx);
        Ok(())
    }

    fn apply_shared_mesh(&mut self, mut model: Json, cx: &mut Context<Self>) -> Result<(), String> {
        let skeleton: Option<SkeletonId> =
            serde_json::from_value(model["skeleton"].take()).map_err(|e| e.to_string())?;
        let slots = model["material_slots"].take();
        let slots: Vec<MaterialSlot> = match slots {
            Json::Null => Vec::new(),
            slots => serde_json::from_value(slots).map_err(|e| e.to_string())?,
        };
        let mut changed = false;
        if let Some(mesh) = self.mesh.as_mut() {
            // The slots come from the geometry; only what is assigned is taken.
            for shared in slots {
                let Some(index) = mesh.material_slots.iter().position(|s| s.id == shared.id) else {
                    continue;
                };
                let slot = &mesh.material_slots[index];
                if slot.material == shared.material && slot.material_id == shared.material_id {
                    continue;
                }
                if let Some(picker) = self.slot_pickers.get(index) {
                    let shown = shared.material.clone().unwrap_or_default();
                    picker.update(cx, |picker, _| picker.set_selected_path(shown));
                }
                let slot = &mut Arc::make_mut(mesh).material_slots[index];
                slot.material = shared.material;
                slot.material_id = shared.material_id;
                changed = true;
            }
        }
        if changed {
            self.mesh_revision += 1;
        }
        self.take_shared_skeleton_ref(skeleton, cx);
        self.is_dirty = true;
        self.refresh_issues();
        Ok(())
    }

    fn take_shared_skeleton_ref(&mut self, id: Option<SkeletonId>, cx: &mut Context<Self>) {
        if id == self.skeleton_ref {
            return;
        }
        self.skeleton_ref = id;
        let link = self.library.link(self.skeleton_ref.as_ref());
        self.apply_link(link);
        self.rescan_library(cx);
    }

    fn take_shared_preview(&mut self, id: Option<SkeletalMeshId>, cx: &mut Context<Self>) {
        if id == self.preview_mesh_ref {
            return;
        }
        self.preview_mesh_ref = id;
        self.preview_loaded_from = None;
        let link = self.mesh_library.link(self.preview_mesh_ref.as_ref());
        self.apply_preview_link(link, cx);
        self.rescan_library(cx);
    }
}

impl SharedModel for SkeletalAnimEditorPanel {
    fn shared_file(&self, _cx: &App) -> Option<PathBuf> {
        self.current_asset_path.clone()
    }

    fn shared_snapshot(&self, _cx: &App) -> Option<Json> {
        self.shared_value()
    }

    fn shared_apply(&mut self, model: Json, window: &mut Window, cx: &mut Context<Self>) {
        self.remote += 1;
        let result = match self.mode {
            EditorMode::Skeleton => self.apply_shared_skeleton(model, window, cx),
            EditorMode::Sequence => self.apply_shared_sequence(model, window, cx),
            EditorMode::Mesh => self.apply_shared_mesh(model, cx),
        };
        if let Err(error) = result {
            log::warn!("skeletal editor: couldn't take a shared change: {error}");
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::{add_key_ids, json, remove_key_ids};

    #[test]
    fn key_ids_are_added_and_removed() {
        let plain = json!({ "tracks": [{ "bone_id": "root", "keyframes": [{ "time": 0.5 }] }] });
        let mut value = plain.clone();
        add_key_ids(&mut value);
        assert_eq!(value["tracks"][0]["id"], json!("root"));
        assert_eq!(value["tracks"][0]["keyframes"][0]["id"], json!("0.5"));
        remove_key_ids(&mut value);
        assert_eq!(value, plain);
    }
}
