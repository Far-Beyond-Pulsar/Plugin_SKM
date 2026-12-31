//! # Skeletal Animation Editor Plugin
//!
//! The editors of every animation asset: sequences, montages, blend spaces,
//! animation graphs, IK rigs, retargeters, pose databases, skeletons and
//! skeletal meshes. They refer to each other by id, never by path. A mesh is
//! made by importing a rigged model (`asset_import`), not from the menu.
//!
//! A skeleton or a sequence can name a skeletal mesh (by id) to draw with it.
//!
//! Old `.skelanim` folders (skeleton and clip in one asset) are converted to a
//! pair of the new assets when opened; the folder is left in place.
//!
//! ## Architecture
//!
//! - **studio**: the frame every editor shares: docks, transport, property rows,
//!   the GPU canvas and the 3D stage (`docs/STUDIO.md`)
//! - **editors**: one thin view per asset kind
//! - **anim_editors**: the headless models the views edit through, and poses from
//!   the real runtime
//! - **asset_formats**: the files an assistant can read, check and write
//! - **core**: the project's asset index, material ids, migration of old folders.
//!   The asset formats, ids, math and skinning are in `skeletal_assets`, which
//!   the importer shares
//! - **rendering**: the renderer behind the 3D stage

rust_i18n::i18n!("locales", fallback = "en");

use std::path::PathBuf;
use std::sync::Arc;

use gpui::*;
use plugin_editor_api::*;
use serde_json::json;
use ui::dock::PanelView;

mod anim_editors;
pub mod asset_formats;
mod asset_ref_editors;
mod cook;
mod core;
mod rendering;
pub mod settings;
#[macro_use]
mod studio;
mod editors;
mod style;

/// Id of the Skeleton editor.
pub const SKELETON_EDITOR_ID: &str = "skeleton-editor";
/// Id of the Animation Sequence editor (which also opens old `.skelanim` folders).
pub const ANIM_SEQUENCE_EDITOR_ID: &str = "animation-sequence-editor";
/// Id of the Skeletal Mesh editor.
pub const SKELETAL_MESH_EDITOR_ID: &str = "skeletal-mesh-editor";
pub const BLEND_SPACE_EDITOR_ID: &str = "blend-space-editor";
pub const ANIMATION_MONTAGE_EDITOR_ID: &str = "animation-montage-editor";
pub const ANIMATION_GRAPH_EDITOR_ID: &str = "animation-graph-editor";
pub const RETARGET_PROFILE_EDITOR_ID: &str = "retarget-profile-editor";
pub const IK_RIG_EDITOR_ID: &str = "ik-rig-editor";
pub const IK_RETARGETER_EDITOR_ID: &str = "ik-retargeter-editor";
pub const POSE_DATABASE_EDITOR_ID: &str = "pose-search-database-editor";
/// Every editor id this plugin provides.
pub const EDITOR_IDS: [&str; 10] = [
    SKELETON_EDITOR_ID,
    ANIM_SEQUENCE_EDITOR_ID,
    SKELETAL_MESH_EDITOR_ID,
    BLEND_SPACE_EDITOR_ID,
    ANIMATION_MONTAGE_EDITOR_ID,
    ANIMATION_GRAPH_EDITOR_ID,
    RETARGET_PROFILE_EDITOR_ID,
    IK_RIG_EDITOR_ID,
    IK_RETARGETER_EDITOR_ID,
    POSE_DATABASE_EDITOR_ID,
];

/// File type of `.skeleton` assets.
pub const SKELETON_FILE_TYPE: &str = "skeleton";
/// File type of `.animseq` assets.
pub const ANIM_SEQUENCE_FILE_TYPE: &str = "animation_sequence";
/// File type of `.skmesh` assets.
pub const SKELETAL_MESH_FILE_TYPE: &str = "skeletal_mesh";
/// File type of the old `.skelanim` folders. Kept so they still open (and
/// convert); it is never offered in the create menu.
pub const LEGACY_FILE_TYPE: &str = "skeletal_animation";
pub const BLEND_SPACE_FILE_TYPE: &str = "blend_space";
pub const ANIMATION_MONTAGE_FILE_TYPE: &str = "animation_montage";
pub const ANIMATION_GRAPH_FILE_TYPE: &str = "animation_graph";
pub const RETARGET_PROFILE_FILE_TYPE: &str = "retarget_profile";
pub const IK_RIG_FILE_TYPE: &str = "ik_rig";
pub const IK_RETARGETER_FILE_TYPE: &str = "ik_retargeter";
pub const POSE_DATABASE_FILE_TYPE: &str = "pose_database";

/// The create-menu entry of one high-level animation asset. Its default
/// content is an empty document written by the real codec, so a new file, which
/// is given its id, opens without repair.
fn animation_asset_file_type(
    kind: anim_editors::kinds::AnimationAssetEditorKind,
) -> FileTypeDefinition {
    use anim_editors::kinds::AnimationAssetEditorKind as K;
    let color = match kind {
        K::BlendSpace => 0x7E57C2,
        K::Montage => 0x26A69A,
        K::Graph => 0xEF5350,
        K::RetargetProfile => 0xFFA726,
        K::IkRig => 0x66BB6A,
        K::IkRetarget => 0x29B6F6,
        K::PoseDb => 0xEC407A,
    };
    FileTypeDefinition {
        id: FileTypeId::new(kind.file_type()),
        extension: kind.extension().to_string(),
        display_name: kind.title().to_string(),
        icon: ui::IconName::Keyframes,
        color: gpui::rgb(color).into(),
        structure: FileStructure::Standalone,
        default_content: kind.default_json(),
        categories: vec!["Animation".to_string()],
        creation_directory: None,
        cook: plugin_editor_api::file_types::copy_file_for_cook,
    }
}

/// Registers this crate's `locales/` as the lookup of the text its plugin
/// registers in English, from the plugin root's `build`.
pub fn register_translations(p: &mut pulsar_plugins::PluginBuilder) {
    pulsar_plugins::translations!(p);
}

/// Whether `editor_id` is one of this plugin's editors.
pub fn provides_editor(editor_id: &str) -> bool {
    EDITOR_IDS.contains(&editor_id)
}

/// The Skeletal Animation Editor Plugin.
#[derive(Default)]
pub struct SkeletalAnimationPlugin;

impl EditorPlugin for SkeletalAnimationPlugin {
    fn metadata(&self) -> PluginMetadata {
        PluginMetadata {
            id: PluginId::new("com.pulsar.skeletal-animation-editor"),
            name: "Skeletal Animation Editor".to_string(),
            version: "0.1.0".into(),
            author: "Pulsar Team".into(),
            description:
                "Editors for skeletons, skeletal meshes and the animation sequences that use them"
                    .to_string(),
        }
    }

    fn file_types(&self) -> Vec<FileTypeDefinition> {
        let mut types = vec![
            FileTypeDefinition {
                id: FileTypeId::new(SKELETON_FILE_TYPE),
                extension: core::assets::SKELETON_EXTENSION.to_string(),
                display_name: "Skeleton".to_string(),
                icon: ui::IconName::Accessibility,
                color: gpui::rgb(0xFF9800).into(),
                structure: FileStructure::Standalone,
                default_content: json!({
                    "id": file_types::NEW_ID_PLACEHOLDER,
                    "version": core::assets::FORMAT_VERSION,
                    "bones": [{
                        "id": "root",
                        "name": "Root",
                        "parent": null,
                        "bind_transform": core::Transform::IDENTITY,
                    }],
                }),
                categories: vec!["Animation".to_string()],
                creation_directory: None,
                cook: plugin_editor_api::file_types::copy_file_for_cook,
            },
            FileTypeDefinition {
                id: FileTypeId::new(ANIM_SEQUENCE_FILE_TYPE),
                extension: core::assets::ANIMSEQ_EXTENSION.to_string(),
                display_name: "Animation Sequence".to_string(),
                icon: ui::IconName::Keyframes,
                color: gpui::rgb(0x2196F3).into(),
                structure: FileStructure::Standalone,
                default_content: json!({
                    "id": file_types::NEW_ID_PLACEHOLDER,
                    "version": core::assets::FORMAT_VERSION,
                    "skeleton": null,
                    "name": "New Animation",
                    "duration": 1.0,
                    "fps": 30.0,
                    "tracks": [],
                }),
                categories: vec!["Animation".to_string()],
                creation_directory: None,
                cook: plugin_editor_api::file_types::copy_file_for_cook,
            },
            FileTypeDefinition {
                id: FileTypeId::new(SKELETAL_MESH_FILE_TYPE),
                extension: core::skmesh::SKMESH_EXTENSION.to_string(),
                display_name: "Skeletal Mesh".to_string(),
                icon: ui::IconName::Cube,
                color: gpui::rgb(0x4CAF50).into(),
                structure: FileStructure::Standalone,
                // Made by importing a rigged model; there is nothing to create
                // from the menu (the empty string hides the type there).
                default_content: json!(""),
                categories: vec!["Animation".to_string()],
                creation_directory: None,
                cook: cook::skeletal_mesh,
            },
            FileTypeDefinition {
                id: FileTypeId::new(LEGACY_FILE_TYPE),
                extension: "skelanim".to_string(),
                display_name: "Skeletal Animation (old)".to_string(),
                icon: ui::IconName::Component,
                color: gpui::rgb(0x9E9E9E).into(),
                structure: FileStructure::FolderBased {
                    marker_file: "skeleton.json".to_string(),
                    template_structure: vec![],
                },
                // Existing folders only; new ones are made as the two assets.
                default_content: json!(""),
                categories: vec!["Animation".to_string()],
                creation_directory: None,
                cook: plugin_editor_api::file_types::copy_file_for_cook,
            },
        ];
        types.extend(
            anim_editors::kinds::AnimationAssetEditorKind::ALL.map(animation_asset_file_type),
        );
        types
    }

    fn editors(&self) -> Vec<EditorMetadata> {
        let mut editors = vec![
            EditorMetadata {
                id: EditorId::new(SKELETON_EDITOR_ID),
                display_name: "Skeleton Editor".to_string(),
                supported_file_types: vec![FileTypeId::new(SKELETON_FILE_TYPE)],
            },
            EditorMetadata {
                id: EditorId::new(ANIM_SEQUENCE_EDITOR_ID),
                display_name: "Animation Sequence Editor".to_string(),
                supported_file_types: vec![
                    FileTypeId::new(ANIM_SEQUENCE_FILE_TYPE),
                    FileTypeId::new(LEGACY_FILE_TYPE),
                ],
            },
            EditorMetadata {
                id: EditorId::new(SKELETAL_MESH_EDITOR_ID),
                display_name: "Skeletal Mesh Editor".to_string(),
                supported_file_types: vec![FileTypeId::new(SKELETAL_MESH_FILE_TYPE)],
            },
        ];
        editors.extend(
            anim_editors::kinds::AnimationAssetEditorKind::ALL.map(|kind| EditorMetadata {
                id: EditorId::new(kind.editor_id()),
                display_name: format!("{} Editor", kind.title()),
                supported_file_types: vec![FileTypeId::new(kind.file_type())],
            }),
        );
        editors
    }

    fn on_load(&mut self) {
        log::info!("Skeletal Animation Editor Plugin loaded");
    }
}

impl EditorPluginEditor for SkeletalAnimationPlugin {
    fn register_editors(&'static self, registry: &mut EditorFactoryRegistry) {
        // The file decides which of the three opens.
        for id in [
            SKELETON_EDITOR_ID,
            ANIM_SEQUENCE_EDITOR_ID,
            SKELETAL_MESH_EDITOR_ID,
        ] {
            registry.register_fn_with_settings(
                EditorId::new(id),
                |file_path, settings, window, cx| {
                    Self::create_editor_with_undo(
                        file_path,
                        Some(&settings.services().undo),
                        window,
                        cx,
                    )
                },
            );
        }
        for kind in anim_editors::kinds::AnimationAssetEditorKind::ALL {
            registry.register_fn_with_settings(
                EditorId::new(kind.editor_id()),
                move |file_path, settings, window, cx| {
                    kind.open(file_path, Some(&settings.services().undo), window, cx)
                },
            );
        }
    }
}

impl EditorPluginStatusbar for SkeletalAnimationPlugin {}
impl EditorPluginAi for SkeletalAnimationPlugin {}
impl EditorPluginComponents for SkeletalAnimationPlugin {
    fn component_definitions(&self) -> Vec<ComponentDefinition> {
        Vec::new()
    }
}
impl SkeletalAnimationPlugin {
    /// Open `file_path` in a new editor panel (for hosts that link this crate).
    /// A `.skeleton` opens the Skeleton editor, an `.animseq` or an old
    /// `.skelanim` folder the Animation Sequence editor, and every higher-level
    /// animation asset (blend space, montage, animation graph, retarget
    /// profile, IK rig, IK retargeter, pose database) its own editor.
    pub fn create_editor(
        file_path: PathBuf,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<Arc<dyn PanelView>, PluginError> {
        Self::create_editor_with_undo(file_path, None, window, cx)
    }

    /// Open the editor named `editor_id` for `file_path` (the built-in
    /// registration path resolves the id from the file type first). Each
    /// higher-level animation asset has its own editor id; the older editors
    /// share the one panel.
    pub fn create_editor_for(
        editor_id: &str,
        file_path: PathBuf,
        undo: Option<&UndoService>,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<Arc<dyn PanelView>, PluginError> {
        let kind = anim_editors::kinds::AnimationAssetEditorKind::ALL
            .into_iter()
            .find(|kind| kind.editor_id() == editor_id);
        match kind {
            Some(kind) => kind.open(file_path, undo, window, cx),
            None => Self::create_editor_with_undo(file_path, undo, window, cx),
        }
    }

    /// open an editor with the host's per-document undo service.
    pub fn create_editor_with_undo(
        file_path: PathBuf,
        undo: Option<&UndoService>,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<Arc<dyn PanelView>, PluginError> {
        if let Some(kind) = anim_editors::kinds::AnimationAssetEditorKind::for_path(&file_path) {
            return kind.open(file_path, undo, window, cx);
        }
        macro_rules! open {
            ($ty:ty, $path:expr) => {{
                let editor = <$ty>::open($path, window, cx)?;
                editor.update(cx, |editor, _| {
                    if let Some(undo) = undo {
                        editor.adopt_undo(undo);
                    }
                });
                Ok(Arc::new(editor) as Arc<dyn PanelView>)
            }};
        }
        let named = |extension: &str| {
            file_path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case(extension))
        };
        if named(core::assets::ANIMSEQ_EXTENSION) {
            open!(editors::sequence::SequenceEditor, file_path)
        } else if named(core::assets::SKELETON_EXTENSION) {
            open!(editors::skeleton::SkeletonEditor, file_path)
        } else if named(core::skmesh::SKMESH_EXTENSION) {
            open!(editors::mesh::MeshEditor, file_path)
        } else if core::migrate::is_legacy_folder(&file_path) {
            let editor =
                editors::sequence::SequenceEditor::open_legacy(file_path, undo.cloned(), cx)?;
            Ok(Arc::new(editor) as Arc<dyn PanelView>)
        } else {
            Err(PluginError::Other {
                message: format!("{} is not an animation asset", file_path.display()),
            })
        }
    }
}

// Static built-ins are instantiated through the Rust API and must not emit the
// process-global dynamic loader symbols shared by every plugin.
#[cfg(not(feature = "builtin"))]
export_plugin!(SkeletalAnimationPlugin);

#[cfg(test)]
mod tests {
    // Not `use super::*`: it would bring in gpui's `test` attribute macro.
    use super::{
        provides_editor, SkeletalAnimationPlugin, ANIM_SEQUENCE_FILE_TYPE, EDITOR_IDS,
        LEGACY_FILE_TYPE, SKELETAL_MESH_FILE_TYPE, SKELETON_FILE_TYPE,
    };
    use plugin_editor_api::EditorPlugin;

    #[test]
    fn every_asset_has_a_file_type_and_an_editor_and_only_imports_and_legacy_cannot_be_created() {
        let plugin = SkeletalAnimationPlugin::default();
        let file_types = plugin.file_types();
        let editors = plugin.editors();

        for (file_type, extension, creatable) in [
            (SKELETON_FILE_TYPE, "skeleton", true),
            (ANIM_SEQUENCE_FILE_TYPE, "animseq", true),
            (SKELETAL_MESH_FILE_TYPE, "skmesh", false),
            (LEGACY_FILE_TYPE, "skelanim", false),
            (super::BLEND_SPACE_FILE_TYPE, "blendspace", true),
            (super::ANIMATION_MONTAGE_FILE_TYPE, "montage", true),
            (super::ANIMATION_GRAPH_FILE_TYPE, "animgraph", true),
            (super::RETARGET_PROFILE_FILE_TYPE, "animretarget", true),
            (super::IK_RIG_FILE_TYPE, "ikrig", true),
            (super::IK_RETARGETER_FILE_TYPE, "ikretarget", true),
            (super::POSE_DATABASE_FILE_TYPE, "posedb", true),
        ] {
            let definition = file_types
                .iter()
                .find(|d| d.id.as_str() == file_type)
                .unwrap_or_else(|| panic!("no file type {file_type}"));
            assert_eq!(definition.extension, extension);
            assert_eq!(definition.is_creatable(), creatable, "{file_type}");
            assert!(
                editors.iter().any(|e| e
                    .supported_file_types
                    .iter()
                    .any(|t| t.as_str() == file_type)),
                "{file_type} has no editor"
            );
        }

        for id in EDITOR_IDS {
            assert!(provides_editor(id));
            assert!(
                editors.iter().any(|e| e.id.as_str() == id),
                "{id} is not listed"
            );
        }
        assert!(!provides_editor("something-else"));
    }

    #[test]
    fn every_high_level_asset_is_registered_end_to_end_with_a_valid_default() {
        use crate::anim_editors::kinds::AnimationAssetEditorKind as K;
        use pulsar_reflection::AssetKind;
        let plugin = SkeletalAnimationPlugin::default();
        let file_types = plugin.file_types();
        let editors = plugin.editors();
        let mut extensions = std::collections::HashSet::new();
        for kind in K::ALL {
            let definition = file_types
                .iter()
                .find(|d| d.id.as_str() == kind.file_type())
                .unwrap_or_else(|| panic!("no file type for {}", kind.title()));
            assert_eq!(definition.extension, kind.extension());
            assert!(
                extensions.insert(definition.extension.clone()),
                "one extension per format"
            );
            assert!(
                definition.is_creatable(),
                "{} is in the create menu",
                kind.title()
            );
            assert!(definition.categories.iter().any(|c| c == "Animation"));
            assert!(provides_editor(kind.editor_id()));
            assert!(editors.iter().any(|e| {
                e.id.as_str() == kind.editor_id()
                    && e.supported_file_types
                        .iter()
                        .any(|t| t.as_str() == kind.file_type())
            }));
            // the menu makes the new file from it; the real codec must accept that
            let folder = tempfile::tempdir().unwrap();
            let made = definition.create_asset(folder.path(), None, |_| false);
            let text = std::fs::read_to_string(made.unwrap()).unwrap();
            let id = kind
                .parses(&text)
                .unwrap_or_else(|e| panic!("{} default content does not load: {e}", kind.title()));
            assert!(!id.is_empty());
            // and it indexes under the kind the picker and Reflection use
            assert_eq!(
                skeletal_assets::dependencies::kind_of_extension(kind.extension()),
                Some(kind.asset_kind())
            );
        }
        assert_eq!(K::ALL.len(), 7);
        assert_eq!(
            skeletal_assets::dependencies::extension_of(
                pulsar_reflection::AnimationMontageAssetKind::KIND
            ),
            Some("montage")
        );
    }
}

/// The plugin's editor provider (the root crate submits it).
pub mod builtin_provider;
