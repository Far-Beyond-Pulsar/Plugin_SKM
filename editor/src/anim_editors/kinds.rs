//! The animation asset kinds: ids, titles, extensions, the content of a new
//! file, and the one place an editor for a kind is opened.

use std::path::PathBuf;
use std::sync::Arc;

use gpui::*;
use plugin_editor_api::{PluginError, UndoService, NEW_ID_PLACEHOLDER};
use serde_json::Value;
use skeletal_assets::anim_graph::AnimationGraphAsset;
use skeletal_assets::blend_space::BlendSpaceAsset;
use skeletal_assets::ik_retarget::IkRetargetAsset;
use skeletal_assets::ik_rig::IkRigAsset;
use skeletal_assets::montage::AnimationMontageAsset;
use skeletal_assets::pose_db::PoseDbAsset;
use skeletal_assets::retarget::RetargetProfileAsset;
use ui::dock::PanelView;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnimationAssetEditorKind {
    BlendSpace,
    Montage,
    Graph,
    RetargetProfile,
    IkRig,
    IkRetarget,
    PoseDb,
}

impl AnimationAssetEditorKind {
    pub const ALL: [Self; 7] = [
        Self::BlendSpace,
        Self::Montage,
        Self::Graph,
        Self::RetargetProfile,
        Self::IkRig,
        Self::IkRetarget,
        Self::PoseDb,
    ];

    /// The kind whose extension names `path`, if any.
    pub fn for_path(path: &std::path::Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?;
        Self::for_extension(&ext)
    }

    /// The kind for a file extension (without the dot), case-insensitive.
    pub fn for_extension(ext: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|kind| kind.extension().eq_ignore_ascii_case(&ext))
    }

    pub fn editor_id(self) -> &'static str {
        match self {
            Self::BlendSpace => "blend-space-editor",
            Self::Montage => "animation-montage-editor",
            Self::Graph => "animation-graph-editor",
            Self::RetargetProfile => "retarget-profile-editor",
            Self::IkRig => "ik-rig-editor",
            Self::IkRetarget => "ik-retargeter-editor",
            Self::PoseDb => "pose-search-database-editor",
        }
    }
    pub fn file_type(self) -> &'static str {
        match self {
            Self::BlendSpace => "blend_space",
            Self::Montage => "animation_montage",
            Self::Graph => "animation_graph",
            Self::RetargetProfile => "retarget_profile",
            Self::IkRig => "ik_rig",
            Self::IkRetarget => "ik_retargeter",
            Self::PoseDb => "pose_database",
        }
    }
    pub fn extension(self) -> &'static str {
        match self {
            Self::BlendSpace => skeletal_assets::blend_space::BLEND_SPACE_EXTENSION,
            Self::Montage => skeletal_assets::montage::MONTAGE_EXTENSION,
            Self::Graph => skeletal_assets::anim_graph::ANIMATION_GRAPH_EXTENSION,
            Self::RetargetProfile => skeletal_assets::retarget::RETARGET_EXTENSION,
            Self::IkRig => skeletal_assets::ik_rig::IK_RIG_EXTENSION,
            Self::IkRetarget => skeletal_assets::ik_retarget::IK_RETARGET_EXTENSION,
            Self::PoseDb => skeletal_assets::pose_db::POSE_DB_EXTENSION,
        }
    }
    pub fn title(self) -> &'static str {
        match self {
            Self::BlendSpace => "Blend Space",
            Self::Montage => "Animation Montage",
            Self::Graph => "Animation Graph",
            Self::RetargetProfile => "Retarget Profile",
            Self::IkRig => "IK Rig",
            Self::IkRetarget => "IK Retargeter",
            Self::PoseDb => "Pose Search Database",
        }
    }
    /// The Reflection asset kind this editor kind edits.
    #[cfg(test)]
    pub fn asset_kind(self) -> &'static str {
        use pulsar_reflection::{
            AnimationGraphAssetKind, AnimationMontageAssetKind, AssetKind, BlendSpaceAssetKind,
            IkRetargeterAssetKind, IkRigAssetKind, PoseDatabaseAssetKind, RetargetProfileAssetKind,
        };
        match self {
            Self::BlendSpace => BlendSpaceAssetKind::KIND,
            Self::Montage => AnimationMontageAssetKind::KIND,
            Self::Graph => AnimationGraphAssetKind::KIND,
            Self::RetargetProfile => RetargetProfileAssetKind::KIND,
            Self::IkRig => IkRigAssetKind::KIND,
            Self::IkRetarget => IkRetargeterAssetKind::KIND,
            Self::PoseDb => PoseDatabaseAssetKind::KIND,
        }
    }

    /// The text of a new, valid, empty asset of this kind, with an id of its
    /// own. Used when a file is opened before it has any.
    pub fn default_text(self) -> String {
        match self {
            Self::BlendSpace => BlendSpaceAsset::default().to_text(),
            Self::Montage => AnimationMontageAsset::default().to_text(),
            Self::Graph => AnimationGraphAsset::default().to_text(),
            Self::RetargetProfile => {
                RetargetProfileAsset::new("New Retarget Profile", None, None).to_text()
            }
            Self::IkRig => IkRigAsset::new("New IK Rig", None).to_text(),
            Self::IkRetarget => IkRetargetAsset::new("New IK Retargeter", None, None).to_text(),
            Self::PoseDb => PoseDbAsset::new("New Pose Database", None).to_text(),
        }
        .unwrap_or_default()
    }

    /// The default content as JSON, the form file type definitions take. Its id
    /// is made with each new file: the definition is made once, so an id in it
    /// would be that of every file.
    pub fn default_json(self) -> Value {
        let mut content = serde_json::from_str(&self.default_text()).unwrap_or(Value::Null);
        if let Some(fields) = content.as_object_mut() {
            fields.insert("id".to_string(), NEW_ID_PLACEHOLDER.into());
        }
        content
    }
}

impl AnimationAssetEditorKind {
    /// Open an editor for the file at `path`. Each kind has its own purpose-built
    /// editor; with the host's undo service, edits join the document's shared history.
    pub fn open(
        self,
        path: PathBuf,
        undo: Option<&UndoService>,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<Arc<dyn PanelView>, PluginError> {
        macro_rules! open {
            ($ty:ty) => {{
                let entity = <$ty>::open(path, window, cx)?;
                if let Some(undo) = undo {
                    entity.update(cx, |editor, _| editor.adopt_undo(undo));
                }
                Ok(Arc::new(entity) as Arc<dyn PanelView>)
            }};
        }
        match self {
            Self::BlendSpace => {
                open!(crate::editors::blend_space::BlendSpaceEditor)
            }
            Self::Montage => {
                open!(crate::editors::montage::MontageEditor)
            }
            Self::Graph => open!(crate::editors::graph::GraphEditor),
            Self::RetargetProfile | Self::IkRetarget => {
                open!(crate::editors::retarget::RetargetEditor)
            }
            Self::IkRig => open!(crate::editors::ik_rig::IkRigEditor),
            Self::PoseDb => open!(crate::editors::pose_search::PoseSearchEditor),
        }
    }

    /// Check that `text` loads as this kind (the registration tests use it).
    #[cfg(test)]
    pub fn parses(self, text: &str) -> Result<String, String> {
        use super::document::AnimAsset;
        match self {
            Self::BlendSpace => BlendSpaceAsset::parse_text(text).map(|(a, _)| a.asset_id()),
            Self::Montage => AnimationMontageAsset::parse_text(text).map(|(a, _)| a.asset_id()),
            Self::Graph => AnimationGraphAsset::parse_text(text).map(|(a, _)| a.asset_id()),
            Self::RetargetProfile => {
                RetargetProfileAsset::parse_text(text).map(|(a, _)| a.asset_id())
            }
            Self::IkRig => IkRigAsset::parse_text(text).map(|(a, _)| a.asset_id()),
            Self::IkRetarget => IkRetargetAsset::parse_text(text).map(|(a, _)| a.asset_id()),
            Self::PoseDb => PoseDbAsset::parse_text(text).map(|(a, _)| a.asset_id()),
        }
    }
}
