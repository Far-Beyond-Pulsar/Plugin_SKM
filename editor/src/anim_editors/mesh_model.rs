//! The Skeletal Mesh editor's document: what a person sets on an imported mesh,
//! which is its skeleton and the material of each slot. The geometry is
//! imported data; it is kept beside the document and never edited.

use rust_i18n::t;
use std::path::Path;
use std::sync::Arc;

use pulsar_reflection::{AssetKind, SkeletalMeshAssetKind};
use serde::{Deserialize, Serialize};
use skeletal_assets::diagnostics::Diagnostic;
use skeletal_assets::ids::{SkeletalMeshId, SkeletonId};
use skeletal_assets::skinning::{bone_influence, joint_vertex_counts};
use skeletal_assets::skmesh::{validate_mesh, MaterialSlot, SkeletalMeshAsset};

use super::document::{AnimAsset, AnimDocument};
use super::selection::AnimSelection;
use super::store::DocStore;
use super::store::Placeholder;
use crate::core::Skeleton;

/// The part of a mesh file that is edited here.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MeshSettings {
    pub id: SkeletalMeshId,
    #[serde(default)]
    pub skeleton: Option<SkeletonId>,
    #[serde(default)]
    pub material_slots: Vec<MaterialSlot>,
}

impl AnimAsset for MeshSettings {
    const SHARED_FIELDS: &'static [&'static str] = &["skeleton", "material_slots/**"];
    fn parse_text(text: &str) -> Result<(Self, bool), String> {
        Ok((
            serde_json::from_str(text).map_err(|e| e.to_string())?,
            false,
        ))
    }
    fn to_text(&self) -> anyhow::Result<String> {
        Ok(serde_json::to_string(self)?)
    }
    fn asset_id(&self) -> String {
        self.id.as_str().to_string()
    }
    fn asset_name(&self) -> String {
        t!("SkeletalEditor.MeshModel.SkeletalMesh").to_string()
    }
    fn set_asset_name(&mut self, _: String) {}
}

/// Reads and writes the settings inside a mesh file. Writing puts them into the
/// file as it is now, so a mesh imported again meanwhile keeps its new geometry.
struct MeshFile(Arc<dyn DocStore>);

impl MeshFile {
    fn mesh(&self, path: &Path) -> anyhow::Result<Option<SkeletalMeshAsset>> {
        let Some(bytes) = self.0.read(path)? else {
            return Ok(None);
        };
        SkeletalMeshAsset::decode(&bytes)
            .map(Some)
            .map_err(anyhow::Error::msg)
    }
}

fn settings(mesh: &SkeletalMeshAsset) -> MeshSettings {
    MeshSettings {
        id: mesh.id.clone(),
        skeleton: mesh.skeleton.clone(),
        material_slots: mesh.material_slots.clone(),
    }
}

impl DocStore for MeshFile {
    fn read(&self, path: &Path) -> anyhow::Result<Option<Vec<u8>>> {
        let mesh = self.mesh(path)?;
        mesh.map(|m| Ok(settings(&m).to_text()?.into_bytes()))
            .transpose()
    }
    fn write_atomic(&self, path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
        let set: MeshSettings = serde_json::from_slice(bytes)?;
        let mut mesh = self.mesh(path)?.ok_or_else(|| {
            anyhow::anyhow!(t!("SkeletalEditor.MeshModel.TheMeshFileIsGoneImport").to_string())
        })?;
        mesh.skeleton = set.skeleton;
        for slot in &mut mesh.material_slots {
            if let Some(set) = set.material_slots.iter().find(|s| s.id == slot.id) {
                *slot = set.clone();
            }
        }
        self.0.write_atomic(path, &mesh.encode())
    }
}

/// A joint as the list shows it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Influence {
    /// Vertices it moves.
    pub vertices: usize,
    pub strongest: f32,
}

pub struct MeshModel {
    pub doc: AnimDocument<MeshSettings>,
    pub selection: AnimSelection,
    /// The geometry the file held when it was opened.
    pub mesh: Arc<SkeletalMeshAsset>,
    /// Vertices each joint moves, in the order of the joints.
    counts: Vec<usize>,
    pub skeleton: Option<Skeleton>,
}

crate::editor_model!(MeshModel, SkeletalMeshAssetKind::KIND, |m| {
    let mut mesh = (*m.mesh).clone();
    mesh.skeleton = m.settings().skeleton.clone();
    mesh.material_slots = m.settings().material_slots.clone();
    mesh.encode()
});

impl MeshModel {
    pub fn open(store: Arc<dyn DocStore>, path: &Path) -> Result<Self, String> {
        let file = MeshFile(store);
        let mesh = file
            .mesh(path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let mesh =
            mesh.ok_or(t!("SkeletalEditor.MeshModel.TheMeshFileDoesNotExist").to_string())?;
        let counts = mesh
            .lod0()
            .map(|lod| joint_vertex_counts(&mesh, lod))
            .unwrap_or_default();
        Ok(Self {
            doc: AnimDocument::open(Arc::new(file), path, "")?,
            selection: AnimSelection::None,
            mesh: Arc::new(mesh),
            counts,
            skeleton: None,
        })
    }

    /// An empty model to show a tab with while [`open`](Self::open) reads
    /// `path` off the UI thread.
    pub fn placeholder(path: &Path) -> Result<Self, String> {
        let empty = SkeletalMeshAsset::new(None).encode();
        Self::open(Arc::new(Placeholder(empty)), path)
    }

    pub fn settings(&self) -> &MeshSettings {
        self.doc.value()
    }

    pub fn influence(&self, bone: &str) -> Option<usize> {
        let joint = self.mesh.joints.iter().position(|j| j.bone == bone)?;
        self.counts.get(joint).copied()
    }

    /// How strongly a bone holds the mesh. Walks every vertex.
    pub fn hold(&self, bone: &str) -> Influence {
        let Some(lod) = self.mesh.lod0() else {
            return Influence::default();
        };
        let weights = bone_influence(&self.mesh, lod, bone);
        Influence {
            vertices: weights.iter().filter(|w| **w > 0.0).count(),
            strongest: weights.iter().copied().fold(0.0, f32::max),
        }
    }

    pub fn set_skeleton(&mut self, id: Option<String>) {
        let id = id.as_deref().and_then(SkeletonId::parse);
        self.doc
            .apply(&t!("SkeletalEditor.MeshModel.Skeleton"), |a| {
                a.skeleton = id
            });
    }

    pub fn set_material(
        &mut self,
        slot: usize,
        path: Option<String>,
        id: Option<pulsar_reflection::MaterialRef>,
    ) {
        self.doc
            .edit(&t!("SkeletalEditor.MeshModel.Material"), None, |a| {
                let Some(slot) = a.material_slots.get_mut(slot) else {
                    return (false, ());
                };
                let same = slot.material == path && slot.material_id == id;
                (slot.material, slot.material_id) = (path, id);
                (!same, ())
            });
    }

    pub fn validation(&self) -> Vec<Diagnostic> {
        validate_mesh(&self.mesh, self.skeleton.as_ref())
            .into_iter()
            .map(|issue| Diagnostic::new(issue.severity, "skmesh.data", issue.message))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anim_editors::document::SaveOutcome;
    use crate::studio::model::EditorModel;

    /// One file, as bytes.
    #[derive(Default)]
    struct OneFile(std::sync::Mutex<Vec<u8>>);
    impl DocStore for OneFile {
        fn read(&self, _: &Path) -> anyhow::Result<Option<Vec<u8>>> {
            Ok(Some(self.0.lock().unwrap().clone()))
        }
        fn write_atomic(&self, _: &Path, bytes: &[u8]) -> anyhow::Result<()> {
            *self.0.lock().unwrap() = bytes.to_vec();
            Ok(())
        }
    }

    #[test]
    fn a_placeholder_cannot_be_saved() {
        let mut model = MeshModel::placeholder(Path::new("a.skmesh")).unwrap();
        assert!(!model.is_dirty());
        assert!(model.save_overwrite().is_err());
    }

    #[test]
    fn a_material_is_saved_into_a_mesh_imported_again_meanwhile() {
        let slot = |id: u64, name: &str| MaterialSlot {
            id,
            name: name.into(),
            ..Default::default()
        };
        let mut mesh = SkeletalMeshAsset::new(None);
        mesh.material_slots = vec![slot(1, "Body")];
        let file = Arc::new(OneFile(mesh.encode().into()));
        let mut model = MeshModel::open(file.clone(), Path::new("a.skmesh")).unwrap();
        model.set_material(0, Some("skin.mat".into()), None);
        assert!(model.is_dirty());
        // The importer writes new geometry with a slot more.
        mesh.material_slots.push(slot(2, "Eyes"));
        *file.0.lock().unwrap() = mesh.encode();
        assert!(matches!(
            model.save().unwrap(),
            SaveOutcome::Conflict { .. }
        ));
        model.save_overwrite().unwrap();
        let now = SkeletalMeshAsset::decode(&file.0.lock().unwrap()).unwrap();
        assert_eq!(now.material_slots.len(), 2);
        assert_eq!(now.material_slots[0].material.as_deref(), Some("skin.mat"));
        assert!(model.undo() && model.is_dirty());
        assert_eq!(model.settings().material_slots[0].material, None);
    }
}
