//! The Skeleton editor's document: bones, sockets and named bone masks. Every
//! edit leaves a skeleton that is valid, or changes nothing.

use rust_i18n::t;
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use pulsar_reflection::{AssetKind, SkeletonAssetKind};
use skeletal_assets::assets::SkeletonAsset;
use skeletal_assets::bone_mask::{validate_library, BoneMaskSpec, MaskBranch, NamedBoneMask};
use skeletal_assets::diagnostics::Diagnostic;
use skeletal_assets::mask_library::unique_name;
use skeletal_assets::skeleton::Bone;
use skeletal_assets::sockets::Socket;

use super::document::AnimDocument;
use super::selection::AnimSelection;
use super::store::DocStore;
use crate::core::{Skeleton, Transform};

/// How a mask starts over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MaskShape {
    WholeBody,
    UpperBody,
    Nothing,
}

pub struct SkeletonModel {
    pub doc: AnimDocument<SkeletonAsset>,
    pub selection: AnimSelection,
    /// The mask being painted, by its place in the list.
    pub mask: usize,
}

crate::editor_model!(SkeletonModel, SkeletonAssetKind::KIND);

impl SkeletonModel {
    pub fn open(store: Arc<dyn DocStore>, path: &Path) -> Result<Self, String> {
        let root = Skeleton {
            bones: vec![Bone {
                id: "root".into(),
                name: "Root".into(),
                parent: None,
                bind_transform: Transform::IDENTITY,
            }],
        };
        Ok(Self {
            doc: AnimDocument::open(store, path, &SkeletonAsset::new(root).to_text())?,
            selection: AnimSelection::None,
            mask: 0,
        })
    }

    pub fn asset(&self) -> &SkeletonAsset {
        self.doc.value()
    }

    pub fn validation(&self) -> Vec<Diagnostic> {
        Vec::new()
    }

    /// Edit the asset; an error leaves it as it was. Edits under one `key` are
    /// one undo step while a drag lasts.
    fn change<R>(
        &mut self,
        label: &str,
        key: Option<&str>,
        f: impl FnOnce(&mut SkeletonAsset, &mut Skeleton) -> Result<R, String>,
    ) -> Result<R, String> {
        self.doc.edit(label, key, |a| {
            let mut skeleton = a.skeleton();
            let made = f(a, &mut skeleton).and_then(|made| {
                a.sockets.validate(&skeleton).map_err(|e| e.to_string())?;
                validate_library(&a.masks, &skeleton)?;
                a.bones = std::mem::take(&mut skeleton.bones);
                Ok(made)
            });
            (made.is_ok(), made)
        })
    }

    // ---- bones ------------------------------------------------------------

    pub fn bone(&self) -> Option<&Bone> {
        match &self.selection {
            AnimSelection::Bone { id } => self.asset().bones.iter().find(|b| b.id == *id),
            _ => None,
        }
    }

    pub fn add_bone(&mut self, parent: Option<String>) -> Result<(), String> {
        let taken: HashSet<&str> = self.asset().bones.iter().map(|b| b.name.as_str()).collect();
        let name = std::iter::once("New Bone".to_string())
            .chain((2..).map(|i| format!("New Bone {i}")))
            .find(|n| !taken.contains(n.as_str()))
            .unwrap_or_default();
        let id = uuid::Uuid::new_v4().to_string();
        let bone = Bone {
            id: id.clone(),
            name,
            parent,
            bind_transform: Transform::IDENTITY,
        };
        self.change(&t!("SkeletalEditor.SkeletonModel.AddBone"), None, |_, s| {
            s.add_bone(bone).map_err(|e| e.to_string())
        })?;
        self.selection = AnimSelection::Bone { id };
        Ok(())
    }

    pub fn rename_bone(&mut self, id: &str, name: String) -> Result<(), String> {
        self.change(
            &t!("SkeletalEditor.SkeletonModel.RenameBone"),
            None,
            |_, s| {
                s.rename_bone(id, name.trim().to_string())
                    .map_err(|e| e.to_string())
            },
        )
    }

    /// A bone and all below it.
    pub fn branch(&self, id: &str) -> Result<HashSet<String>, String> {
        self.asset()
            .skeleton()
            .subtree_ids(id)
            .map_err(|e| e.to_string())
    }

    /// Whether `parent` may carry `id`: a bone cannot hang from its own branch.
    pub fn can_hang(&self, id: &str, parent: Option<&str>) -> Result<(), String> {
        let mut trial = self.asset().skeleton();
        trial.reparent_bone(id, parent).map_err(|e| e.to_string())
    }

    /// Delete a bone and all below it, with their sockets and mask weights.
    /// What other assets hold on them is the caller's to check.
    pub fn delete_branch(&mut self, id: &str) -> Result<usize, String> {
        let gone = self.branch(id)?;
        let parent = self
            .asset()
            .bones
            .iter()
            .find(|b| b.id == id)
            .and_then(|b| b.parent.clone());
        if gone.len() == self.asset().bones.len() {
            return Err(t!("SkeletalEditor.SkeletonModel.ASkeletonNeedsAtLeastOne").to_string());
        }
        self.change(
            &t!("SkeletalEditor.SkeletonModel.DeleteBone"),
            None,
            |a, s| {
                s.remove_subtree(id).map_err(|e| e.to_string())?;
                a.sockets.remove_for_bones(&gone);
                for mask in &mut a.masks {
                    mask.spec.branches.retain(|b| !gone.contains(&b.bone));
                }
                Ok(())
            },
        )?;
        self.selection = parent.map_or(AnimSelection::None, |id| AnimSelection::Bone { id });
        Ok(gone.len())
    }

    pub fn reparent(&mut self, id: &str, parent: Option<&str>) -> Result<(), String> {
        self.change(
            &t!("SkeletalEditor.SkeletonModel.ChangeParent"),
            None,
            |_, s| s.reparent_bone(id, parent).map_err(|e| e.to_string()),
        )
    }

    pub fn set_rest(&mut self, id: &str, to: Transform) -> Result<(), String> {
        self.change(
            &t!("SkeletalEditor.SkeletonModel.MoveBone"),
            Some(&format!("rest:{id}")),
            |_, s| s.set_bind_transform(id, to).map_err(|e| e.to_string()),
        )
    }

    // ---- sockets ----------------------------------------------------------

    pub fn socket(&self) -> Option<&Socket> {
        match &self.selection {
            AnimSelection::Socket { id } => self.asset().sockets.get(id),
            _ => None,
        }
    }

    pub fn add_socket(&mut self, bone: String) -> Result<(), String> {
        let taken = |n: &str| self.asset().sockets.iter().any(|s| s.name == n);
        let name = (1..)
            .map(|i| format!("Socket {i}"))
            .find(|n| !taken(n))
            .unwrap_or_default();
        let id = uuid::Uuid::new_v4().to_string();
        let socket = Socket {
            id: id.clone(),
            name,
            bone_id: bone,
            local_transform: Transform::IDENTITY,
        };
        self.change(
            &t!("SkeletalEditor.SkeletonModel.AddSocket"),
            None,
            |a, s| a.sockets.add(s, socket).map_err(|e| e.to_string()),
        )?;
        self.selection = AnimSelection::Socket { id };
        Ok(())
    }

    /// `label` is a translation key: it names the undo step and keys the merge.
    pub fn edit_socket(
        &mut self,
        id: &str,
        label: &str,
        f: impl FnOnce(&mut Socket),
    ) -> Result<(), String> {
        let shown = t!(label);
        let mut socket = self
            .asset()
            .sockets
            .get(id)
            .cloned()
            .ok_or(t!("SkeletalEditor.SkeletonModel.ThatSocketIsGone").to_string())?;
        let old = socket.clone();
        f(&mut socket);
        if socket == old {
            return Ok(());
        }
        self.change(&shown, Some(&format!("{label}:{id}")), |a, s| {
            a.sockets.set(s, socket).map_err(|e| e.to_string())
        })
    }

    pub fn delete_socket(&mut self, id: &str) -> Result<(), String> {
        self.change(
            &t!("SkeletalEditor.SkeletonModel.DeleteSocket"),
            None,
            |a, _| a.sockets.remove(id).map(|_| ()).map_err(|e| e.to_string()),
        )?;
        self.selection = AnimSelection::None;
        Ok(())
    }

    // ---- masks ------------------------------------------------------------

    pub fn painted(&self) -> Option<&NamedBoneMask> {
        let masks = &self.asset().masks;
        masks.get(self.mask).or(masks.last())
    }

    /// Each bone's weight in the painted mask, in the skeleton's order.
    pub fn weights(&self) -> Vec<f32> {
        let spec = self.painted().map(|m| &m.spec);
        spec.map_or(Vec::new(), |s| s.weights(&self.asset().skeleton()))
    }

    /// The weight a bone sets itself, rather than taking its parent's.
    pub fn own_weight(&self, bone: &str) -> Option<f32> {
        let branches = &self.painted()?.spec.branches;
        branches.iter().find(|b| b.bone == bone).map(|b| b.weight)
    }

    pub fn add_mask(&mut self) -> Result<(), String> {
        let name = unique_name(&self.asset().masks, "Mask");
        let spec = BoneMaskSpec::default();
        self.change(&t!("SkeletalEditor.SkeletonModel.AddMask"), None, |a, _| {
            a.masks.push(NamedBoneMask { name, spec });
            Ok(())
        })?;
        self.mask = self.asset().masks.len() - 1;
        Ok(())
    }

    fn edit_mask(
        &mut self,
        label: &str,
        key: Option<&str>,
        f: impl FnOnce(&mut NamedBoneMask),
    ) -> Result<(), String> {
        let at = self.mask.min(self.asset().masks.len().saturating_sub(1));
        self.change(label, key, |a, _| {
            f(a.masks
                .get_mut(at)
                .ok_or(t!("SkeletalEditor.SkeletonModel.AddAMaskFirst").to_string())?);
            Ok(())
        })
    }

    pub fn rename_mask(&mut self, name: &str) -> Result<(), String> {
        let name = name.trim().to_string();
        if name.is_empty() {
            return Err(t!("SkeletalEditor.SkeletonModel.AMaskNeedsAName").to_string());
        }
        let own = self.painted().map(|m| m.name.clone());
        if own.as_ref() != Some(&name) && self.asset().masks.iter().any(|m| m.name == name) {
            return Err(t!(
                "SkeletalEditor.SkeletonModel.ThereAlreadyIsAMaskNamed",
                name = name
            )
            .to_string());
        }
        self.edit_mask(&t!("SkeletalEditor.SkeletonModel.RenameMask"), None, |m| {
            m.name = name
        })
    }

    /// Give a bone, and what follows it, a weight.
    pub fn paint(&mut self, bone: &str, weight: f32) -> Result<(), String> {
        // Later branches win, so a child's own weight must come after its parent's.
        let order = self.asset().skeleton();
        let order: Vec<String> = order
            .depth_first()
            .iter()
            .map(|(b, _)| b.id.clone())
            .collect();
        let weight = weight.clamp(0.0, 1.0);
        self.edit_mask(
            &t!("SkeletalEditor.SkeletonModel.PaintMask"),
            Some(&format!("paint:{bone}")),
            |m| {
                let branches = &mut m.spec.branches;
                match branches.iter_mut().find(|b| b.bone == bone) {
                    Some(b) => b.weight = weight,
                    None => {
                        branches.push(MaskBranch {
                            bone: bone.to_string(),
                            depth: None,
                            weight,
                        });
                        branches.sort_by_key(|b| order.iter().position(|id| *id == b.bone));
                    }
                }
            },
        )
    }

    /// Let a bone take its parent's weight again.
    pub fn unpaint(&mut self, bone: &str) -> Result<(), String> {
        self.edit_mask(&t!("SkeletalEditor.SkeletonModel.ClearWeight"), None, |m| {
            m.spec.branches.retain(|b| b.bone != bone)
        })
    }

    pub fn set_other_bones(&mut self, weight: f32) -> Result<(), String> {
        self.edit_mask(
            &t!("SkeletalEditor.SkeletonModel.OtherBones"),
            Some("other bones"),
            |m| m.spec.default_weight = weight.clamp(0.0, 1.0),
        )
    }

    pub fn invert(&mut self) -> Result<(), String> {
        self.edit_mask(&t!("SkeletalEditor.SkeletonModel.InvertMask"), None, |m| {
            m.spec.default_weight = 1.0 - m.spec.default_weight;
            for b in &mut m.spec.branches {
                b.weight = 1.0 - b.weight;
            }
        })
    }

    pub fn shape(&mut self, shape: MaskShape) -> Result<(), String> {
        let skeleton = self.asset().skeleton();
        let order = skeleton.depth_first();
        let spine = order
            .iter()
            .find(|(b, _)| b.name.to_lowercase().contains("spine"));
        let (rest, from) = match shape {
            MaskShape::WholeBody => (1.0, None),
            MaskShape::Nothing => (0.0, None),
            MaskShape::UpperBody => {
                let spine = spine.ok_or(
                    t!("SkeletalEditor.SkeletonModel.NoBoneIsNamedSpineClick").to_string(),
                )?;
                (0.0, Some(spine.0.id.clone()))
            }
        };
        self.edit_mask(
            &t!("SkeletalEditor.SkeletonModel.StartMaskOver"),
            None,
            |m| {
                m.spec.default_weight = rest;
                m.spec.branches = from
                    .map(|bone| MaskBranch {
                        bone,
                        depth: None,
                        weight: 1.0,
                    })
                    .into_iter()
                    .collect();
            },
        )
    }

    pub fn delete_mask(&mut self) -> Result<(), String> {
        let at = self.mask.min(self.asset().masks.len().saturating_sub(1));
        self.change(
            &t!("SkeletalEditor.SkeletonModel.DeleteMask"),
            None,
            |a, _| {
                if at < a.masks.len() {
                    a.masks.remove(at);
                }
                Ok(())
            },
        )?;
        self.mask = at.saturating_sub(1);
        Ok(())
    }

    pub fn set_preview(&mut self, mesh: Option<String>) -> Result<(), String> {
        let mesh = mesh.as_deref().and_then(crate::core::SkeletalMeshId::parse);
        self.change(&t!("SkeletalEditor.SkeletonModel.Mesh"), None, |a, _| {
            a.preview_mesh = mesh;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anim_editors::store::MemStore;
    use crate::studio::model::EditorModel;

    fn model() -> SkeletonModel {
        let bone = |id: &str, parent: Option<&str>| Bone {
            id: id.into(),
            name: id.into(),
            parent: parent.map(Into::into),
            bind_transform: Transform::IDENTITY,
        };
        let bones = vec![
            bone("hips", None),
            bone("spine", Some("hips")),
            bone("arm", Some("spine")),
            bone("leg", Some("hips")),
        ];
        let store = MemStore::default();
        store.put(
            "a.skeleton",
            &SkeletonAsset::new(Skeleton { bones }).to_text(),
        );
        SkeletonModel::open(Arc::new(store), Path::new("a.skeleton")).unwrap()
    }

    #[test]
    fn a_mask_follows_its_parents_and_undoes_as_one_stroke() {
        let mut m = model();
        m.add_mask().unwrap();
        m.paint("arm", 0.5).unwrap();
        m.doc.end_gesture();
        for w in [0.2, 0.6, 1.0] {
            m.paint("spine", w).unwrap();
        }
        m.doc.end_gesture();
        // The arm was painted first and still keeps its own weight.
        assert_eq!(m.weights(), [0.0, 1.0, 0.5, 0.0]);
        m.unpaint("arm").unwrap();
        assert_eq!(m.weights(), [0.0, 1.0, 1.0, 0.0]);
        m.invert().unwrap();
        assert_eq!(m.weights(), [1.0, 0.0, 0.0, 1.0]);
        assert!(m.undo() && m.undo() && m.undo());
        assert_eq!(m.weights(), [0.0, 0.0, 0.5, 0.0]);
        m.shape(MaskShape::UpperBody).unwrap();
        assert_eq!(m.weights(), [0.0, 1.0, 1.0, 0.0]);
    }

    #[test]
    fn deleting_a_branch_takes_its_sockets_and_weights_and_undo_brings_them_back() {
        let mut m = model();
        m.add_socket("arm".into()).unwrap();
        m.add_mask().unwrap();
        m.paint("arm", 1.0).unwrap();
        m.doc.end_gesture();
        assert_eq!(m.delete_branch("spine"), Ok(2));
        assert_eq!(m.bone().unwrap().id, "hips");
        assert!(m.asset().sockets.is_empty() && m.asset().masks[0].spec.branches.is_empty());
        assert!(m.undo());
        assert_eq!(m.asset().bones.len(), 4);
        assert_eq!(m.asset().sockets.iter().count(), 1);
        assert_eq!(m.own_weight("arm"), Some(1.0));
        assert!(m.delete_branch("hips").is_err(), "the last bone stays");
    }

    #[test]
    fn a_refused_edit_changes_nothing() {
        let mut m = model();
        m.add_socket("arm".into()).unwrap();
        m.add_socket("leg".into()).unwrap();
        let id = m.socket().unwrap().id.clone();
        let made = m.generation();
        assert!(m
            .edit_socket(&id, "Rename", |s| s.name = "Socket 1".into())
            .is_err());
        assert!(m.reparent("spine", Some("arm")).is_err());
        assert!(
            m.can_hang("spine", Some("arm")).is_err() && m.can_hang("arm", Some("leg")).is_ok()
        );
        assert_eq!(m.generation(), made);
        assert_eq!(m.asset().sockets.get(&id).unwrap().name, "Socket 2");
    }
}
