//! The character an editor poses, read in the background.

use rust_i18n::t;
use std::rc::Rc;
use std::sync::Arc;

use gpui::*;
use pulsar_reflection::{AssetKind, SkeletalMeshAssetKind, SkeletonAssetKind};

use super::shell::Studio;
use crate::anim_editors::graph_preview::ProjectAssets;
use crate::anim_editors::refs::ProjectRefIndex;
use crate::anim_editors::skin_preview::{load_rig, Rig};
use crate::core::asset_index;
use crate::core::{evaluate_world_transforms, AnimationClip, Skeleton};
use crate::studio::stage::World;

/// Where the bones are when nothing plays.
pub fn bind_world(skeleton: &Skeleton) -> World {
    let still = AnimationClip {
        name: String::new(),
        duration: 1.0,
        fps: 30.0,
        tracks: Vec::new(),
    };
    evaluate_world_transforms(skeleton, &still, 0.0)
}

/// One character and what is known about it.
#[derive(Default)]
pub struct RigSlot {
    wanted: Option<(Option<String>, Option<String>)>,
    pub rig: Option<Rc<Rig>>,
    pub error: Option<String>,
    pub loading: bool,
    /// The character that just arrived is another one, not a newer version of
    /// the one shown: the camera has to find it.
    pub fresh: bool,
    /// The revision of the files it was read from.
    revision: u64,
}

impl RigSlot {
    /// Read the character again when it is next asked for.
    pub fn forget(&mut self) {
        self.wanted = None;
    }

    /// Say the character is on its way while what names it is still being read.
    pub fn await_document(&mut self) {
        if self.wanted.is_none() {
            self.loading = true;
        }
    }

    /// The revision of the files this character comes from.
    fn revision_now(&self) -> u64 {
        let of = |kind, id: Option<&str>| id.map_or(0, |id| asset_index::revision(kind, id));
        let skeleton = self.wanted.as_ref().and_then(|w| w.0.as_deref());
        let mesh = self
            .rig
            .as_ref()
            .and_then(|r| r.mesh.as_ref())
            .map(|m| m.id.as_str());
        of(SkeletonAssetKind::KIND, skeleton) + of(SkeletalMeshAssetKind::KIND, mesh)
    }

    /// What to say while there is no character to show.
    pub fn message(&self) -> Option<String> {
        if self.rig.is_some() {
            None
        } else if self.loading {
            Some(t!("SkeletalEditor.Rig.LoadingTheCharacter").to_string())
        } else {
            Some(
                self.error
                    .clone()
                    .unwrap_or_else(|| t!("SkeletalEditor.Rig.PickASkeletonToSeeIt").to_string()),
            )
        }
    }
}

/// Read the character of `skeleton` (drawn with `mesh`, if given) unless it is
/// the one in the slot. `ready` runs when it arrives.
pub fn follow<E: Studio>(
    this: &mut E,
    slot: fn(&mut E) -> &mut RigSlot,
    skeleton: Option<String>,
    mesh: Option<String>,
    ready: fn(&mut E, &mut Context<E>),
    cx: &mut Context<E>,
) {
    let wanted = (skeleton.clone(), mesh.clone());
    let root = this.shell().root.clone();
    let place = slot(this);
    let same = place.wanted.as_ref() == Some(&wanted);
    if same && (place.loading || place.revision == place.revision_now()) {
        return;
    }
    place.fresh = !same || place.rig.is_none();
    place.wanted = Some(wanted.clone());
    place.error = None;
    place.loading = skeleton.is_some();
    let Some(id) = skeleton else {
        place.rig = None;
        ready(this, cx);
        return;
    };
    cx.spawn(async move |this, cx| {
        let loaded = cx
            .background_executor()
            .spawn(async move {
                asset_index::ensure_indexed(&root);
                let mut rig = load_rig(&root, &ProjectAssets::new(&root), &id)?;
                if let Some(mesh) = mesh {
                    rig.mesh = ProjectRefIndex::new(&root)
                        .locate_path(SkeletalMeshAssetKind::KIND, &mesh)
                        .and_then(|p| skeletal_assets::skmesh::load_skmesh_asset(&p).ok())
                        .map(Arc::new)
                        .or(rig.mesh);
                }
                Ok::<Rig, String>(rig)
            })
            .await;
        let _ = this.update(cx, |this, cx| {
            let place = slot(this);
            if place.wanted.as_ref() != Some(&wanted) {
                return;
            }
            place.loading = false;
            let failed = loaded.is_err();
            match loaded {
                Ok(rig) => place.rig = Some(Rc::new(rig)),
                Err(error) => {
                    place.rig = None;
                    place.error = Some(error);
                }
            }
            place.revision = place.revision_now();
            if failed {
                place.fresh = true;
            }
            ready(this, cx);
            cx.notify();
        });
    })
    .detach();
}
