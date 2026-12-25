//! The animated, skinned preview of the Montage and Blend Space editors.
//!
//! The pose is not sampled by the editor: it comes from a transient
//! [`AnimInstance`] on the real runtime, the way a skeletal mesh component runs
//! one. A Montage is compiled and played on a Slot over the reference pose; a
//! Blend Space is played by a Blend Space Player fed by two parameters. The
//! instance lives only in the editor; unsaved edits are served to the compiler
//! through an overlay over the project assets, so the preview shows what is on
//! screen, and every advance uses `UpdateMode::Scrub`, so scrubbing and playing
//! the preview never produces a gameplay event.
//!
//! The posed skeleton goes to the viewport's own scene builder and renderer,
//! drawn offscreen, so the mesh is skinned exactly as in the Sequence editor.

use rust_i18n::t;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use serde_json::json;
use skeletal_assets::anim_graph::catalogue::ParamType;
use skeletal_assets::anim_graph::{
    data_connection, instantiate_node, refresh_node_pins, AnimationGraphAsset,
};
use skeletal_assets::assets::{AnimSeqAsset, SkeletonAsset};
use skeletal_assets::blend_space::BlendSpaceAsset;
use skeletal_assets::diagnostics::{has_errors, Diagnostic};
use skeletal_assets::ik_retarget::IkRetargetAsset;
use skeletal_assets::ik_rig::IkRigAsset;
use skeletal_assets::montage::AnimationMontageAsset;
use skeletal_assets::pose_db::PoseDbAsset;
use skeletal_assets::retarget::RetargetProfileAsset;
use skeletal_assets::runtime::anim_instance::{AnimInstance, TimeStep, UpdateMode};
use skeletal_assets::runtime::clip::CompiledClip;
use skeletal_assets::runtime::graph::compile::{compile_graph, AssetSource};
use skeletal_assets::runtime::montage::{CompiledMontage, MontageHandle, Phase};
use skeletal_assets::runtime::pose::{Pose, RuntimeSkeleton};
use skeletal_assets::skeleton::Skeleton;
use skeletal_assets::skmesh::SkeletalMeshAsset;

use crate::core::Mat4;

use super::graph_preview::ProjectAssets;

/// A skeleton, its runtime form and a mesh to skin with it.
pub struct Rig {
    pub skeleton_ref: pulsar_reflection::AssetRef<pulsar_reflection::SkeletonAssetKind>,
    pub skeleton: Skeleton,
    pub runtime: Arc<RuntimeSkeleton>,
    pub mesh: Option<Arc<SkeletalMeshAsset>>,
}

impl Rig {
    pub fn new(asset: &SkeletonAsset, mesh: Option<SkeletalMeshAsset>) -> Result<Self, String> {
        let skeleton = asset.skeleton();
        let runtime = Arc::new(
            RuntimeSkeleton::new(asset.id.as_str(), &skeleton)?
                .with_mask_library(asset.masks.clone()),
        );
        Ok(Self {
            skeleton_ref: asset.id.to_ref(),
            skeleton,
            runtime,
            mesh: mesh.map(Arc::new),
        })
    }
}

/// The project assets with the document being edited standing in for its saved
/// copy, so a preview of unsaved work compiles what the editor shows.
pub struct OverlaySource<'a> {
    pub base: &'a dyn AssetSource,
    pub blend_space: Option<Arc<BlendSpaceAsset>>,
    pub montage: Option<Arc<AnimationMontageAsset>>,
}

impl AssetSource for OverlaySource<'_> {
    fn skeleton(&self, id: &str) -> Option<Arc<SkeletonAsset>> {
        self.base.skeleton(id)
    }
    fn sequence(&self, id: &str) -> Option<Arc<AnimSeqAsset>> {
        self.base.sequence(id)
    }
    fn blend_space(&self, id: &str) -> Option<Arc<BlendSpaceAsset>> {
        match &self.blend_space {
            Some(own) if own.id.as_str() == id => Some(own.clone()),
            _ => self.base.blend_space(id),
        }
    }
    fn montage(&self, id: &str) -> Option<Arc<AnimationMontageAsset>> {
        match &self.montage {
            Some(own) if own.id.as_str() == id => Some(own.clone()),
            _ => self.base.montage(id),
        }
    }
    fn graph(&self, id: &str) -> Option<Arc<AnimationGraphAsset>> {
        self.base.graph(id)
    }
    fn ik_rig(&self, id: &str) -> Option<Arc<IkRigAsset>> {
        self.base.ik_rig(id)
    }
    fn retarget_profile(&self, id: &str) -> Option<Arc<RetargetProfileAsset>> {
        self.base.retarget_profile(id)
    }
    fn ik_retargeter(&self, id: &str) -> Option<Arc<IkRetargetAsset>> {
        self.base.ik_retargeter(id)
    }
    fn pose_db(&self, id: &str) -> Option<Arc<PoseDbAsset>> {
        self.base.pose_db(id)
    }
}

fn add(
    asset: &mut AnimationGraphAsset,
    id: &str,
    ty: &str,
    x: f32,
    props: &[(&str, serde_json::Value)],
) -> Result<(), String> {
    let params: Vec<(String, ParamType)> = asset
        .parameters
        .iter()
        .map(|p| (p.name.clone(), p.ty))
        .collect();
    let lookup = |name: &str| params.iter().find(|p| p.0 == name).map(|p| p.1);
    let mut node = instantiate_node(id, ty, (x, 0.0), &lookup)
        .ok_or_else(|| t!("SkeletalEditor.SkinPreview.UnknownNodeTypeTy", ty = ty).to_string())?;
    for (key, value) in props {
        node.properties.insert((*key).to_string(), value.clone());
    }
    let lost = refresh_node_pins(&mut node, &lookup);
    debug_assert!(lost.is_empty());
    asset.main.add_node(node)
}

fn wire(
    asset: &mut AnimationGraphAsset,
    from: (&str, &str),
    to: (&str, &str),
) -> Result<(), String> {
    asset
        .main
        .add_connection(data_connection(from.0, from.1, to.0, to.1))
}

fn finish(
    asset: &AnimationGraphAsset,
    source: &dyn AssetSource,
) -> Result<AnimInstance, Vec<Diagnostic>> {
    let output = compile_graph(asset, source);
    let Some(graph) = output.graph else {
        return Err(output.diagnostics);
    };
    if has_errors(&output.diagnostics) {
        return Err(output.diagnostics);
    }
    let mut instance = AnimInstance::new(graph.skeleton.clone());
    instance
        .set_graph(graph)
        .map_err(|e| vec![Diagnostic::error("preview.instance", e)])?;
    Ok(instance)
}

/// A Montage played on a transient instance over a looping base sequence, or
/// over the reference pose.
pub struct MontagePreview {
    instance: AnimInstance,
    montage: Arc<CompiledMontage>,
    handle: Option<MontageHandle>,
    /// What the graph was built from: the slots and the base.
    stage: (Vec<(String, String)>, Option<String>),
    clips: HashMap<String, Arc<CompiledClip>>,
    /// The time shown. After `length` it counts the blend out.
    at: f32,
    pub length: f32,
}

fn montage_stage(
    asset: &AnimationMontageAsset,
    base: Option<&str>,
) -> (Vec<(String, String)>, Option<String>) {
    let mut slots: Vec<(String, String)> = Vec::new();
    for t in &asset.tracks {
        if !slots.iter().any(|s| s.0 == t.slot && s.1 == t.group) {
            slots.push((t.slot.clone(), t.group.clone()));
        }
    }
    (slots, base.map(str::to_string))
}

impl MontagePreview {
    /// A graph with one Slot per slot the Montage uses, chained over the base,
    /// with the Montage compiled against the same skeleton.
    pub fn build(
        asset: &AnimationMontageAsset,
        rig: &Rig,
        source: &dyn AssetSource,
        base: Option<&str>,
    ) -> Result<Self, Vec<Diagnostic>> {
        let stage = montage_stage(asset, base);
        let mut clips = HashMap::new();
        let montage = Self::compile(asset, rig, source, &mut clips)?;
        Ok(Self {
            instance: Self::graph(&stage, rig, source)?,
            length: montage.length,
            montage,
            handle: None,
            stage,
            clips,
            at: f32::NAN,
        })
    }

    /// Follow an edit. Only what the edit touches is compiled again.
    pub fn update(
        &mut self,
        asset: &AnimationMontageAsset,
        rig: &Rig,
        source: &dyn AssetSource,
        base: Option<&str>,
    ) -> Result<(), Vec<Diagnostic>> {
        let stage = montage_stage(asset, base);
        let montage = Self::compile(asset, rig, source, &mut self.clips)?;
        if stage != self.stage {
            self.instance = Self::graph(&stage, rig, source)?;
            self.stage = stage;
        }
        self.length = montage.length;
        self.montage = montage;
        self.at = f32::NAN;
        Ok(())
    }

    fn compile(
        asset: &AnimationMontageAsset,
        rig: &Rig,
        source: &dyn AssetSource,
        clips: &mut HashMap<String, Arc<CompiledClip>>,
    ) -> Result<Arc<CompiledMontage>, Vec<Diagnostic>> {
        if asset.tracks.is_empty() {
            return Err(vec![Diagnostic::error(
                "preview.no_tracks",
                t!("SkeletalEditor.SkinPreview.TheMontageHasNoTrackTo").to_string(),
            )]);
        }
        CompiledMontage::compile(asset, &rig.runtime, &mut |id| {
            if let Some(hit) = clips.get(id) {
                return Some(hit.clone());
            }
            let clip = Arc::new(CompiledClip::compile_shared(
                &source.sequence(id)?,
                &rig.runtime,
            ));
            clips.insert(id.to_string(), clip.clone());
            Some(clip)
        })
        .map(Arc::new)
        .map_err(|m| vec![Diagnostic::error("preview.montage", m)])
    }

    fn graph(
        (slots, base): &(Vec<(String, String)>, Option<String>),
        rig: &Rig,
        source: &dyn AssetSource,
    ) -> Result<AnimInstance, Vec<Diagnostic>> {
        let step =
            |r: Result<(), String>| r.map_err(|m| vec![Diagnostic::error("preview.graph", m)]);
        let mut graph = AnimationGraphAsset::default();
        match base {
            Some(clip) => step(add(
                &mut graph,
                "base",
                "anim.sequence_player",
                0.0,
                &[("sequence", json!(clip)), ("looping", json!("loop"))],
            ))?,
            None => step(add(&mut graph, "base", "anim.reference_pose", 0.0, &[]))?,
        }
        let mut previous = "base".to_string();
        for (i, (slot, group)) in slots.iter().enumerate() {
            let id = format!("slot{i}");
            step(add(
                &mut graph,
                &id,
                "anim.slot",
                100.0 + 100.0 * i as f32,
                &[("slot", json!(slot)), ("group", json!(group))],
            ))?;
            step(wire(&mut graph, (&previous, "pose"), (&id, "source")))?;
            previous = id;
        }
        step(wire(&mut graph, (&previous, "pose"), ("output", "pose")))?;
        finish_with_skeleton(&graph, rig, source)
    }

    /// When it starts to blend out by itself, if it ends at all.
    fn leaves(&self) -> Option<f32> {
        let m = &self.montage;
        let lead = m.blend_out_time.unwrap_or(0.0).max(0.0);
        let last = m
            .sections
            .iter()
            .filter(|s| s.start < m.length)
            .max_by(|a, b| a.start.total_cmp(&b.start));
        let ends = last.is_none_or(|s| s.next.is_none());
        ends.then_some((m.length - lead).max(0.0))
    }

    /// The length with the part of the blend out that follows the last frame.
    pub fn total(&self) -> f32 {
        let out = self.leaves().map(|t| t + self.montage.blend_out.duration);
        self.length.max(out.unwrap_or(0.0))
    }

    /// The pose at a time on the Montage. A runtime cannot run backwards, so any
    /// other time than the one shown starts it again and puts it there. Nothing
    /// is reported to gameplay.
    pub fn pose_at(&mut self, time: f32) -> Arc<Pose> {
        let time = time.clamp(0.0, self.total().max(0.0));
        if (time - self.at).abs() < 1e-5 {
            return self.instance.pose().clone();
        }
        let Some(graph) = self.instance.graph().cloned() else {
            return self.instance.pose().clone();
        };
        let mut fresh = AnimInstance::new(graph.skeleton.clone());
        if fresh.set_graph(graph).is_err() {
            return self.instance.pose().clone();
        }
        fresh.advance(time, TimeStep::Variable, UpdateMode::Scrub);
        self.handle = fresh.play_montage(self.montage.clone(), 1.0, None).ok();
        if let Some(handle) = self.handle {
            let set = &mut fresh.montages;
            set.update(
                time.min(self.montage.blend_in.duration)
                    .min(self.length * 0.99),
            );
            match self.leaves().filter(|leave| time > *leave) {
                Some(leave) => {
                    // One small step makes it notice the end, the next blends.
                    set.seek(handle, leave as f64);
                    set.update(1e-4);
                    set.update(time - leave);
                }
                None => {
                    set.seek(handle, time as f64);
                }
            }
        }
        self.at = time;
        self.instance = fresh;
        self.instance
            .advance(0.0, TimeStep::Variable, UpdateMode::Scrub)
    }

    /// Play on from the time shown, following the links between sections.
    /// Returns the new time, or `None` when the Montage is over.
    pub fn play(&mut self, dt: f32) -> Option<f32> {
        self.instance
            .advance(dt, TimeStep::Variable, UpdateMode::Scrub);
        let now = self.instance.montages.get(self.handle?)?;
        let at = now.position as f32;
        let over = now.phase == Phase::BlendingOut && at >= self.length - 1e-4;
        self.at = if over { self.at.max(at) + dt } else { at };
        Some(self.at)
    }

    #[cfg(test)]
    pub fn instance(&self) -> &AnimInstance {
        &self.instance
    }
}

/// A Blend Space played at an x/y input.
pub struct BlendSpacePreview {
    instance: AnimInstance,
    pub input: (f32, f32),
}

impl BlendSpacePreview {
    pub fn build(
        asset: &BlendSpaceAsset,
        rig: &Rig,
        source: &dyn AssetSource,
    ) -> Result<Self, Vec<Diagnostic>> {
        let err = |m: String| vec![Diagnostic::error("preview.graph", m)];
        let mut graph = AnimationGraphAsset::default();
        graph
            .parameters
            .push(skeletal_assets::anim_graph::GraphParameter::new(
                "X",
                ParamType::Float,
            ));
        graph
            .parameters
            .push(skeletal_assets::anim_graph::GraphParameter::new(
                "Y",
                ParamType::Float,
            ));
        add(
            &mut graph,
            "x",
            "anim.get_parameter",
            0.0,
            &[("parameter", json!("X"))],
        )
        .map_err(err)?;
        add(
            &mut graph,
            "y",
            "anim.get_parameter",
            0.0,
            &[("parameter", json!("Y"))],
        )
        .map_err(err)?;
        add(
            &mut graph,
            "player",
            "anim.blend_space_player",
            200.0,
            &[
                ("blend_space", json!(asset.id.as_str())),
                ("looping", json!("loop")),
            ],
        )
        .map_err(err)?;
        wire(&mut graph, ("x", "value"), ("player", "x")).map_err(err)?;
        wire(&mut graph, ("y", "value"), ("player", "y")).map_err(err)?;
        wire(&mut graph, ("player", "pose"), ("output", "pose")).map_err(err)?;
        let instance = finish_with_skeleton(&graph, rig, source)?;
        Ok(Self {
            instance,
            input: (0.0, 0.0),
        })
    }

    pub fn set_input(&mut self, x: f32, y: f32) {
        self.input = (x, y);
        let _ = self.instance.set_float("X", x);
        let _ = self.instance.set_float("Y", y);
    }

    /// Run the player forward by `dt` seconds and return the pose.
    pub fn advance(&mut self, dt: f32) -> Arc<Pose> {
        self.instance
            .advance(dt, TimeStep::Variable, UpdateMode::Scrub)
    }

    #[cfg(test)]
    pub fn instance(&self) -> &AnimInstance {
        &self.instance
    }
}

fn finish_with_skeleton(
    graph: &AnimationGraphAsset,
    rig: &Rig,
    source: &dyn AssetSource,
) -> Result<AnimInstance, Vec<Diagnostic>> {
    // The preview graph names no skeleton of its own; the rig is the skeleton.
    let mut graph = graph.clone();
    graph.skeleton = Some(rig.skeleton_ref.clone());
    finish(&graph, source)
}

/// World matrices per bone id for `pose`, the form the viewport scene builder poses with.
pub fn world_of(rig: &Rig, pose: &Pose) -> HashMap<String, Mat4> {
    let mesh_space = rig.runtime.to_mesh_space(&pose.bones);
    let mut out = HashMap::with_capacity(mesh_space.len());
    for bone in &rig.skeleton.bones {
        if let Some(i) = rig.runtime.bone(&bone.id) {
            out.insert(bone.id.clone(), Mat4(mesh_space[i].to_cols_array()));
        }
    }
    out
}

/// Load the rig of skeleton `id` from the project, with the mesh the skeleton
/// names as its preview mesh or else the first mesh built for it.
pub fn load_rig(root: &Path, assets: &ProjectAssets, id: &str) -> Result<Rig, String> {
    use crate::anim_editors::refs::{ProjectRefIndex, RefIndex};
    use pulsar_reflection::{AssetKind, SkeletalMeshAssetKind};
    let skeleton = assets
        .skeleton(id)
        .ok_or(t!("SkeletalEditor.SkinPreview.TheSkeletonCouldNotBeLoaded").to_string())?;
    let index = ProjectRefIndex::new(root);
    let preferred = skeleton
        .preview_mesh
        .as_ref()
        .map(|m| m.as_str().to_string());
    let mesh = preferred
        .into_iter()
        .chain(
            index
                .candidates(SkeletalMeshAssetKind::KIND)
                .into_iter()
                .filter(|c| c.primary_skeleton.as_deref() == Some(id))
                .map(|c| c.id),
        )
        .find_map(|mesh_id| {
            let path = index.locate_path(SkeletalMeshAssetKind::KIND, &mesh_id)?;
            skeletal_assets::skmesh::load_skmesh_asset(&path).ok()
        });
    Rig::new(&skeleton, mesh)
}

#[cfg(test)]
mod tests;
