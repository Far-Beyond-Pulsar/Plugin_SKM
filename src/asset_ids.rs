//! How the cook finds this plugin's assets by id (`pulsar_content::AssetIdReader`).
//!
//! Every animation asset carries its id in its own file, and components and
//! other assets link it by that id. A cook of a project the editor has not
//! indexed reads the ids, and what a skinned mesh (a binary file) names, from
//! the files themselves.

use pulsar_content::{AssetIdReader, FileAssetId, ScriptNamedFiles};
use pulsar_reflection::{
    AnimationGraphAssetKind, AnimationMontageAssetKind, AnimationSequenceAssetKind, AssetKind,
    BlendSpaceAssetKind, IkRetargeterAssetKind, IkRigAssetKind, PoseDatabaseAssetKind,
    RetargetProfileAssetKind, SkeletalMeshAssetKind, SkeletonAssetKind,
};
use skeletal_assets::dependencies::{extract, EdgeRole};
use skeletal_assets::skmesh::SkeletalMeshAsset;

/// The id of the `kind` asset in `bytes`, and what it names.
fn read(kind: &str, bytes: &[u8]) -> Result<FileAssetId, String> {
    let extracted = extract(kind, bytes)?;
    let mut file = FileAssetId {
        id: extracted.id,
        ..Default::default()
    };
    for edge in extracted.edges {
        match edge.role {
            EdgeRole::Hard => file.references.push(vec![edge.target_id]),
            EdgeRole::Hint => file.editor_only.push(edge.target_id),
        }
    }
    // A slot names its material by id, and by path for older files.
    if kind == SkeletalMeshAssetKind::KIND {
        for slot in SkeletalMeshAsset::decode(bytes)?.material_slots {
            let ways: Vec<String> = slot
                .material_id
                .map(|id| id.as_str().to_owned())
                .into_iter()
                .chain(slot.material.filter(|path| !path.is_empty()))
                .collect();
            if !ways.is_empty() {
                file.references.push(ways);
            }
        }
    }
    Ok(file)
}

macro_rules! readers {
    ($p:ident: $($kind:ty),* $(,)?) => {$(
        $p.add(AssetIdReader {
            origin: $p.origin(),
            kind: <$kind as AssetKind>::KIND,
            extension: <$kind as AssetKind>::EXTENSIONS[0],
            read: |bytes| read(<$kind as AssetKind>::KIND, bytes),
        });
    )*};
}

/// Register a reader for every asset kind of this plugin.
pub(crate) fn build(p: &mut pulsar_plugins::PluginBuilder) {
    readers!(p:
        SkeletonAssetKind,
        SkeletalMeshAssetKind,
        AnimationSequenceAssetKind,
        BlendSpaceAssetKind,
        AnimationMontageAssetKind,
        AnimationGraphAssetKind,
        RetargetProfileAssetKind,
        IkRigAssetKind,
        IkRetargeterAssetKind,
        PoseDatabaseAssetKind,
    );
    // The nodes that play a sequence or a Montage also take its file name
    // (`AnimationComponent::asset_named`), so a cook must ship what it matches.
    for extension in [
        AnimationSequenceAssetKind::EXTENSIONS[0],
        AnimationMontageAssetKind::EXTENSIONS[0],
    ] {
        p.add(ScriptNamedFiles {
            origin: p.origin(),
            extension,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use skeletal_assets::assets::AnimSeqAsset;
    use skeletal_assets::ids::SkeletonId;
    use skeletal_assets::skmesh::MaterialSlot;

    /// #2458: a skinned mesh is binary, so what it names ships only because
    /// its reader says so.
    #[test]
    fn a_skinned_mesh_names_its_skeleton_and_materials() {
        let skeleton = "5f0c2a44-91c7-4a8e-9a53-2f4d6b1e8c10";
        let mut mesh = SkeletalMeshAsset::new(Some(SkeletonId::parse(skeleton).unwrap()));
        mesh.material_slots.push(MaterialSlot {
            id: 1,
            name: "body".into(),
            material_id: None,
            material: Some("materials/body.mat".into()),
        });
        let file = read(SkeletalMeshAssetKind::KIND, &mesh.encode()).unwrap();
        assert_eq!(file.id, mesh.id.as_str());
        assert_eq!(
            file.references,
            [
                vec![skeleton.to_owned()],
                vec!["materials/body.mat".to_owned()]
            ]
        );
    }

    #[test]
    fn a_preview_mesh_is_for_the_editor_only() {
        let mesh = "9c3e7b21-2d4a-4f0b-8e6c-1a5d7f9b3c42";
        let mut sequence = AnimSeqAsset::new(
            None,
            skeletal_assets::animation::AnimationClip {
                name: "Walk".into(),
                duration: 1.0,
                fps: 30.0,
                tracks: Vec::new(),
            },
        );
        sequence.preview_mesh = Some(skeletal_assets::ids::SkeletalMeshId::parse(mesh).unwrap());
        let file = read(
            AnimationSequenceAssetKind::KIND,
            sequence.to_text().as_bytes(),
        )
        .unwrap();
        assert_eq!(file.id, sequence.id.as_str());
        assert!(file.references.is_empty());
        assert_eq!(file.editor_only, [mesh]);
    }
}
