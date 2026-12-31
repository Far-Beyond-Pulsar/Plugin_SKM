//! Retargeter model. A Retarget Profile maps bones, or the limbs of two IK
//! rigs; an IK Retargeter always maps limbs and can plant them. Both are a
//! table of what each part of the target follows, and that table is what is
//! edited here: a [`Line`] is read from either file and written back to it.

use rust_i18n::t;
use std::path::Path;
use std::sync::Arc;

use pulsar_reflection::{
    AssetKind, AssetRef, IkRetargeterAssetKind, IkRigAssetKind, RetargetProfileAssetKind,
};
use skeletal_assets::diagnostics::Diagnostic;
use skeletal_assets::ik_retarget::{ChainRetarget, FkSettings, IkRetargetAsset, IkSettings};
use skeletal_assets::ik_rig::IkRigAsset;
use skeletal_assets::math::Transform;
use skeletal_assets::retarget::{
    BoneMapping, BoneRotation, ChainMapping, RetargetPose, RetargetProfileAsset, RootScale,
    RotationMode, TranslationMode,
};
use skeletal_assets::runtime::ikrig::CompiledIkRig;
use skeletal_assets::runtime::pose::RuntimeSkeleton;
use skeletal_assets::runtime::retarget::RetargetPlan;
use skeletal_assets::skeleton::Skeleton;

use super::document::{AnimAsset, AnimDocument, SaveOutcome};
use super::ik_rig_model::words;
use super::selection::AnimSelection;
use super::store::DocStore;
use crate::studio::model::EditorModel;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Source,
    Target,
}

impl Side {
    pub fn title(self) -> String {
        match self {
            Self::Source => t!("SkeletalEditor.Retarget.Source").to_string(),
            Self::Target => t!("SkeletalEditor.Retarget.Target").to_string(),
        }
    }
}

pub fn quat_mul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let ([ax, ay, az, aw], [bx, by, bz, bw]) = (a, b);
    [
        aw * bx + ax * bw + ay * bz - az * by,
        aw * by - ax * bz + ay * bw + az * bx,
        aw * bz + ax * by - ay * bx + az * bw,
        aw * bw - ax * bx - ay * by - az * bz,
    ]
}

pub fn euler_of(q: [f32; 4]) -> [f32; 3] {
    let t = Transform::from_trs([0.0; 3], q, [1.0; 3]);
    t.rotation.to_array()
}

fn set_turn(pose: &mut RetargetPose, bone: &str, q: [f32; 4]) {
    pose.bone_rotations.retain(|b| b.bone != bone);
    let turned = q[0].abs().max(q[1].abs()).max(q[2].abs()) > 1e-5;
    if turned {
        let l = q.iter().map(|v| v * v).sum::<f32>().sqrt();
        pose.bone_rotations.push(BoneRotation {
            bone: bone.to_string(),
            rotation: q.map(|v| v / l),
        });
    }
}

fn plain(name: &str) -> String {
    let kept = name.chars().filter(|c| c.is_ascii_alphanumeric());
    kept.collect::<String>().to_ascii_lowercase()
}

/// What one limb or bone of the target does.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    /// The target's chain name or bone id.
    pub to: String,
    pub from: Option<String>,
    pub spread: RotationMode,
    /// How much of the rotation is copied, where the file can say so.
    pub amount: Option<f32>,
    pub carry: TranslationMode,
    pub carry_amount: Option<f32>,
    pub plant: Option<IkSettings>,
}

impl Line {
    fn new(to: &str) -> Self {
        Self {
            to: to.to_string(),
            from: None,
            spread: RotationMode::default(),
            amount: None,
            carry: TranslationMode::default(),
            carry_amount: None,
            plant: None,
        }
    }
}

/// How the body as a whole moves. What a file cannot say is `None`.
#[derive(Clone, Debug, PartialEq)]
pub struct Body {
    pub turn: f32,
    pub travel: f32,
    /// Extra scale across the ground and up.
    pub scale: Option<[f32; 2]>,
    pub offset: Option<[f32; 3]>,
    /// The size ratio, measured or given.
    pub ratio: Option<RootScale>,
    pub bones: Option<[Option<String>; 2]>,
}

pub enum Doc {
    Profile(AnimDocument<RetargetProfileAsset>),
    Rigs(AnimDocument<IkRetargetAsset>),
}

/// Do the same with whichever document is open.
macro_rules! each {
    ($doc:expr, $d:ident => $body:expr) => {
        match $doc {
            Doc::Profile($d) => $body,
            Doc::Rigs($d) => $body,
        }
    };
}

/// One of the two characters, read from the assets the document names.
#[derive(Default)]
pub struct Character {
    pub skeleton: Option<Skeleton>,
    pub rig: Option<Arc<IkRigAsset>>,
}

pub struct RetargetModel {
    pub doc: Doc,
    pub selection: AnimSelection,
    characters: [Character; 2],
}

fn write_profile(a: &mut RetargetProfileAsset, by_limb: bool, line: &Line) {
    let id = || uuid::Uuid::new_v4().to_string();
    if by_limb {
        let at = a.chain_map.iter().position(|m| m.target_chain == line.to);
        let Some(from) = &line.from else {
            at.map(|i| a.chain_map.remove(i));
            return;
        };
        let to = ChainMapping {
            id: at.map_or_else(id, |i| a.chain_map[i].id.clone()),
            source_chain: from.clone(),
            target_chain: line.to.clone(),
            rotation: line.spread,
            rotation_alpha: line.amount.unwrap_or(1.0),
            translation: line.carry,
            translation_alpha: line.carry_amount.unwrap_or(1.0),
        };
        match at {
            Some(i) => a.chain_map[i] = to,
            None => a.chain_map.push(to),
        }
    } else {
        let at = a.bone_map.iter().position(|m| m.target_bone == line.to);
        let Some(from) = &line.from else {
            at.map(|i| a.bone_map.remove(i));
            return;
        };
        let to = BoneMapping {
            id: at.map_or_else(id, |i| a.bone_map[i].id.clone()),
            source_bone: from.clone(),
            target_bone: line.to.clone(),
            rotation: line.spread,
            translation: line.carry,
        };
        match at {
            Some(i) => a.bone_map[i] = to,
            None => a.bone_map.push(to),
        }
    }
}

fn write_rigs(a: &mut IkRetargetAsset, line: &Line) {
    let at = a.chains.iter().position(|c| c.target_chain == line.to);
    let to = ChainRetarget {
        id: at.map_or_else(
            || uuid::Uuid::new_v4().to_string(),
            |i| a.chains[i].id.clone(),
        ),
        target_chain: line.to.clone(),
        source_chain: line.from.clone(),
        fk: FkSettings {
            enabled: true,
            rotation: line.spread,
            rotation_alpha: line.amount.unwrap_or(1.0),
            translation: line.carry,
            translation_alpha: line.carry_amount.unwrap_or(1.0),
        },
        ik: line.plant.clone().unwrap_or_default(),
    };
    match at {
        Some(i) => a.chains[i] = to,
        None => a.chains.push(to),
    }
}

impl RetargetModel {
    /// Open either file; its extension says which it is.
    pub fn open(store: Arc<dyn DocStore>, path: &Path) -> Result<Self, String> {
        let name = path
            .file_stem()
            .map_or("Retarget".into(), |n| n.to_string_lossy());
        let rigs = path.extension().is_some_and(|e| {
            e.eq_ignore_ascii_case(skeletal_assets::ik_retarget::IK_RETARGET_EXTENSION)
        });
        let doc = if rigs {
            let text = IkRetargetAsset::new(name, None, None).to_text();
            Doc::Rigs(AnimDocument::open(store, path, &text.unwrap_or_default())?)
        } else {
            let text = RetargetProfileAsset::new(name, None, None).to_text();
            Doc::Profile(AnimDocument::open(store, path, &text.unwrap_or_default())?)
        };
        Ok(Self {
            doc,
            selection: AnimSelection::None,
            characters: Default::default(),
        })
    }

    pub fn character(&self, side: Side) -> &Character {
        &self.characters[side as usize]
    }
    pub fn character_mut(&mut self, side: Side) -> &mut Character {
        &mut self.characters[side as usize]
    }

    pub fn name(&self) -> String {
        each!(&self.doc, d => d.value().asset_name())
    }

    pub fn rename(&mut self, name: &str) {
        let name = name.trim().to_string();
        each!(&mut self.doc, d => d.edit(&t!("SkeletalEditor.RetargetModel.Rename"), None, |a| {
            let changed = !name.is_empty() && a.name != name;
            if changed {
                a.name = name;
            }
            (changed, ())
        }));
    }

    pub fn is_profile(&self) -> bool {
        matches!(self.doc, Doc::Profile(_))
    }

    /// Whether limbs are mapped, and not single bones.
    pub fn by_limb(&self) -> bool {
        match &self.doc {
            Doc::Profile(d) => d.value().maps_by_chain(),
            Doc::Rigs(_) => true,
        }
    }

    // ---- characters -------------------------------------------------------

    pub fn rig_id(&self, side: Side) -> Option<String> {
        let [a, b] = each!(&self.doc, d => [&d.value().source_rig, &d.value().target_rig]);
        let id = if side == Side::Source { a } else { b };
        id.as_ref().map(|r| r.as_str().to_string())
    }

    pub fn skeleton_id(&self, side: Side) -> Option<String> {
        let id = |r: &AssetRef<_>| r.as_str().to_string();
        match (&self.doc, side) {
            (Doc::Profile(d), Side::Source) => d.value().source_skeleton.as_ref().map(id),
            (Doc::Profile(d), Side::Target) => d.value().target_skeleton.as_ref().map(id),
            (Doc::Rigs(_), _) => self.character(side).rig.as_ref()?.skeleton.as_ref().map(id),
        }
    }

    pub fn set_skeleton(&mut self, side: Side, id: Option<&str>) {
        let id = id.and_then(AssetRef::parse);
        if let Doc::Profile(d) = &mut self.doc {
            d.apply(
                &t!("SkeletalEditor.RetargetModel.SetSkeleton"),
                |a| match side {
                    Side::Source => a.source_skeleton = id,
                    Side::Target => a.target_skeleton = id,
                },
            );
        }
    }

    pub fn set_rig(&mut self, side: Side, id: Option<&str>) -> Result<(), String> {
        let id = id.and_then(AssetRef::<IkRigAssetKind>::parse);
        if id.is_none() && self.is_profile() {
            return Err(t!("SkeletalEditor.RetargetModel.MapByBonesInsteadOfTaking").to_string());
        }
        each!(&mut self.doc, d => d.apply(&t!("SkeletalEditor.RetargetModel.SetIKRig"), |a| match side {
            Side::Source => a.source_rig = id,
            Side::Target => a.target_rig = id,
        }));
        Ok(())
    }

    /// Map a profile by the limbs of these two rigs, or by bones. The file
    /// holds one table only: the other is dropped (undo brings it back).
    pub fn map_by(&mut self, rigs: Option<[&str; 2]>) {
        let Doc::Profile(d) = &mut self.doc else {
            return;
        };
        let [source, target] = match rigs {
            Some(ids) => ids.map(AssetRef::parse),
            None => [None, None],
        };
        d.apply(
            &t!("SkeletalEditor.RetargetModel.ChangeWhatIsMapped"),
            |a| {
                match source.is_some() && target.is_some() {
                    true => a.bone_map.clear(),
                    false => a.chain_map.clear(),
                }
                (a.source_rig, a.target_rig) = (source, target);
            },
        );
        self.selection = AnimSelection::None;
    }

    // ---- the table --------------------------------------------------------

    /// The names a line can have on one side: id and label.
    pub fn parts(&self, side: Side) -> Vec<(String, String)> {
        let c = self.character(side);
        if self.by_limb() {
            let chains = c.rig.as_ref().map_or(&[][..], |r| &r.chains[..]);
            chains
                .iter()
                .map(|c| (c.name.clone(), words(&c.name)))
                .collect()
        } else {
            let bones = c
                .skeleton
                .as_ref()
                .map(|s| s.depth_first())
                .unwrap_or_default();
            bones
                .iter()
                .map(|(b, _)| (b.id.clone(), b.name.clone()))
                .collect()
        }
    }

    fn stored(&self) -> Vec<Line> {
        match &self.doc {
            Doc::Rigs(d) => d
                .value()
                .chains
                .iter()
                .map(|c| Line {
                    to: c.target_chain.clone(),
                    from: c.source_chain.clone(),
                    // The file can also switch copying off; that is one of the modes here.
                    spread: if c.fk.enabled {
                        c.fk.rotation
                    } else {
                        RotationMode::None
                    },
                    amount: Some(c.fk.rotation_alpha),
                    carry: if c.fk.enabled {
                        c.fk.translation
                    } else {
                        TranslationMode::None
                    },
                    carry_amount: Some(c.fk.translation_alpha),
                    plant: Some(c.ik.clone()),
                })
                .collect(),
            Doc::Profile(d) if self.by_limb() => d
                .value()
                .chain_map
                .iter()
                .map(|m| Line {
                    to: m.target_chain.clone(),
                    from: Some(m.source_chain.clone()),
                    spread: m.rotation,
                    amount: Some(m.rotation_alpha),
                    carry: m.translation,
                    carry_amount: Some(m.translation_alpha),
                    plant: None,
                })
                .collect(),
            Doc::Profile(d) => d
                .value()
                .bone_map
                .iter()
                .map(|m| Line {
                    to: m.target_bone.clone(),
                    from: Some(m.source_bone.clone()),
                    spread: m.rotation,
                    carry: m.translation,
                    ..Line::new("")
                })
                .collect(),
        }
    }

    fn fresh(&self, to: &str) -> Line {
        let mut line = Line::new(to);
        if self.by_limb() {
            (line.amount, line.carry_amount) = (Some(1.0), Some(1.0));
        }
        if !self.is_profile() {
            let rig = self.character(Side::Target).rig.as_ref();
            let goal = rig
                .and_then(|r| r.chain(to))
                .is_some_and(|c| c.goal.is_some());
            line.plant = Some(IkSettings {
                enabled: goal,
                ..IkSettings::default()
            });
        }
        line
    }

    /// One line for each part of the target, then lines whose part is gone.
    pub fn lines(&self) -> Vec<Line> {
        let mut stored = self.stored();
        let mut out: Vec<Line> = self
            .parts(Side::Target)
            .iter()
            .map(|(id, _)| match stored.iter().position(|l| l.to == *id) {
                Some(i) => stored.remove(i),
                None => self.fresh(id),
            })
            .collect();
        out.append(&mut stored);
        out
    }

    pub fn line(&self, to: &str) -> Option<Line> {
        self.lines().into_iter().find(|l| l.to == to)
    }

    fn write(&mut self, label: &str, merge: Option<&str>, lines: &[Line]) {
        let by_limb = self.by_limb();
        match &mut self.doc {
            Doc::Profile(d) => d.edit(label, merge, |a| {
                lines.iter().for_each(|l| write_profile(a, by_limb, l));
                (true, ())
            }),
            Doc::Rigs(d) => d.edit(label, merge, |a| {
                lines.iter().for_each(|l| write_rigs(a, l));
                (true, ())
            }),
        }
    }

    /// Change one line. Its number fields are kept in range.
    /// `label` is a translation key: it names the undo step and keys the merge.
    pub fn edit_line(
        &mut self,
        to: &str,
        label: &str,
        f: impl FnOnce(&mut Line),
    ) -> Result<(), String> {
        let shown = t!(label);
        let old = self
            .line(to)
            .ok_or(t!("SkeletalEditor.RetargetModel.ThatLineIsGone").to_string())?;
        let mut new = old.clone();
        f(&mut new);
        for v in [&mut new.amount, &mut new.carry_amount]
            .into_iter()
            .flatten()
        {
            *v = v.clamp(0.0, 1.0);
        }
        if let Some(plant) = &mut new.plant {
            plant.blend_to_source = plant.blend_to_source.clamp(0.0, 1.0);
            plant.scale_vertical = plant.scale_vertical.max(0.01);
            plant.extension = plant.extension.max(0.01);
            let rig = self.character(Side::Target).rig.as_ref();
            let chain = rig.and_then(|r| r.chain(to));
            if plant.enabled && chain.is_some_and(|c| c.goal.is_none()) {
                return Err(t!(
                    "SkeletalEditor.RetargetModel.ToHasNoGoalInThe",
                    to = words(to)
                )
                .to_string());
            }
        }
        if new != old {
            self.write(&shown, Some(&format!("{label}:{to}")), &[new]);
        }
        Ok(())
    }

    /// The parts of the source a target part could follow: the same name
    /// first, then names that hold one another.
    pub fn suggestions(&self, to: &str) -> Vec<String> {
        let label = |side, id: &str| {
            let parts = self.parts(side);
            parts.into_iter().find(|p| p.0 == id).map(|p| plain(&p.1))
        };
        let Some(t) = label(Side::Target, to).filter(|t| !t.is_empty()) else {
            return Vec::new();
        };
        let (mut same, mut near) = (Vec::new(), Vec::new());
        for (id, name) in self.parts(Side::Source) {
            let s = plain(&name);
            if s == t {
                same.push(id);
            } else if !s.is_empty() && (s.contains(&t) || t.contains(&s)) {
                near.push(id);
            }
        }
        same.append(&mut near);
        same
    }

    /// Let every line that follows nothing follow the one part of its name.
    /// Returns how many did.
    pub fn match_by_name(&mut self) -> usize {
        let names: Vec<(String, String)> = self
            .parts(Side::Source)
            .into_iter()
            .map(|(id, name)| (id, plain(&name)))
            .collect();
        let labels = self.parts(Side::Target);
        let found: Vec<Line> = self
            .lines()
            .into_iter()
            .filter(|l| l.from.is_none())
            .filter_map(|mut line| {
                let name = plain(&labels.iter().find(|p| p.0 == line.to)?.1);
                let mut same = names.iter().filter(|n| n.1 == name);
                let from = same.next()?;
                if same.next().is_some() {
                    return None;
                }
                line.from = Some(from.0.clone());
                Some(line)
            })
            .collect();
        if !found.is_empty() {
            self.write(
                &t!("SkeletalEditor.RetargetModel.MatchByName"),
                None,
                &found,
            );
        }
        found.len()
    }

    /// The bones a line's part has on one side.
    pub fn bones(&self, side: Side, part: &str) -> Vec<String> {
        if !self.by_limb() {
            return vec![part.to_string()];
        }
        let c = self.character(side);
        let (Some(rig), Some(sk)) = (&c.rig, &c.skeleton) else {
            return Vec::new();
        };
        let chain = rig.chain(part);
        chain
            .and_then(|c| rig.chain_bones(sk, c))
            .unwrap_or_default()
    }

    /// The line a problem is about, by its part's name or its id in the file.
    pub fn part_at(&self, at: &str) -> Option<String> {
        if self.line(at).is_some() {
            return Some(at.to_string());
        }
        match &self.doc {
            Doc::Profile(d) => {
                let a = d.value();
                let chain = a
                    .chain_map
                    .iter()
                    .find(|m| m.id == at)
                    .map(|m| &m.target_chain);
                let bone = a
                    .bone_map
                    .iter()
                    .find(|m| m.id == at)
                    .map(|m| &m.target_bone);
                chain.or(bone).cloned()
            }
            Doc::Rigs(d) => {
                let c = d.value().chains.iter().find(|c| c.id == at)?;
                Some(c.target_chain.clone())
            }
        }
    }

    // ---- the body ---------------------------------------------------------

    pub fn body(&self) -> Body {
        match &self.doc {
            Doc::Profile(d) => {
                let r = &d.value().root;
                Body {
                    turn: r.rotation_alpha,
                    travel: r.translation_alpha,
                    scale: None,
                    offset: None,
                    ratio: Some(r.scale),
                    bones: Some([r.source_root.clone(), r.target_root.clone()]),
                }
            }
            Doc::Rigs(d) => {
                let r = &d.value().root;
                Body {
                    turn: r.rotation_alpha,
                    travel: r.translation_alpha,
                    scale: Some([r.scale_horizontal, r.scale_vertical]),
                    offset: Some(r.offset),
                    ratio: None,
                    bones: None,
                }
            }
        }
    }

    /// `label` is a translation key: it names the undo step and keys the merge.
    pub fn edit_body(&mut self, label: &str, f: impl FnOnce(&mut Body)) {
        let shown = t!(label);
        let old = self.body();
        let mut b = old.clone();
        f(&mut b);
        if b == old {
            return;
        }
        let (turn, travel) = (b.turn.clamp(0.0, 1.0), b.travel.clamp(0.0, 1.0));
        match &mut self.doc {
            Doc::Profile(d) => d.edit(&shown, Some(label), |a| {
                (a.root.rotation_alpha, a.root.translation_alpha) = (turn, travel);
                if let Some(ratio) = b.ratio {
                    a.root.scale = match ratio {
                        RootScale::Fixed { factor } => RootScale::Fixed {
                            factor: factor.max(0.01),
                        },
                        auto => auto,
                    };
                }
                if let Some([source, target]) = b.bones {
                    (a.root.source_root, a.root.target_root) = (source, target);
                }
                (true, ())
            }),
            Doc::Rigs(d) => d.edit(&shown, Some(label), |a| {
                (a.root.rotation_alpha, a.root.translation_alpha) = (turn, travel);
                if let Some([wide, high]) = b.scale {
                    a.root.scale_horizontal = wide.max(0.01);
                    a.root.scale_vertical = high.max(0.01);
                }
                a.root.offset = b.offset.unwrap_or(a.root.offset);
                (true, ())
            }),
        }
    }

    // ---- matching the rest poses ------------------------------------------

    fn rest(&self, side: Side) -> &RetargetPose {
        let [a, b] = each!(&self.doc, d => [&d.value().source_pose, &d.value().target_pose]);
        if side == Side::Source {
            a
        } else {
            b
        }
    }

    /// How a bone is turned from its reference pose, as a quaternion.
    pub fn turn(&self, side: Side, bone: &str) -> [f32; 4] {
        let turned = self
            .rest(side)
            .bone_rotations
            .iter()
            .find(|b| b.bone == bone);
        turned.map_or([0.0, 0.0, 0.0, 1.0], |b| b.rotation)
    }

    pub fn has_turns(&self, side: Side) -> bool {
        !self.rest(side).bone_rotations.is_empty()
    }

    pub fn set_turn(&mut self, side: Side, bone: &str, q: [f32; 4]) {
        let merge = format!("turn:{side:?}:{bone}");
        each!(&mut self.doc, d => d.edit(&t!("SkeletalEditor.RetargetModel.MatchPose"), Some(&merge), |a| {
            let pose = if side == Side::Source { &mut a.source_pose } else { &mut a.target_pose };
            set_turn(pose, bone, q);
            (true, ())
        }));
    }

    pub fn clear_turns(&mut self, side: Side) {
        each!(&mut self.doc, d => d.apply(&t!("SkeletalEditor.RetargetModel.ResetPose"), |a| {
            let pose = if side == Side::Source { &mut a.source_pose } else { &mut a.target_pose };
            *pose = RetargetPose::default();
        }));
    }

    /// What the game would run.
    pub fn plan(
        &self,
        source: &Arc<RuntimeSkeleton>,
        target: &Arc<RuntimeSkeleton>,
    ) -> Option<RetargetPlan> {
        let compiled = |side: Side, skeleton: &RuntimeSkeleton| {
            let rig = self.character(side).rig.as_ref()?;
            Some(Arc::new(CompiledIkRig::compile(rig, skeleton).0))
        };
        let rigs = compiled(Side::Source, source).zip(compiled(Side::Target, target));
        let (s, t) = (source.clone(), target.clone());
        Some(match &self.doc {
            Doc::Profile(d) => RetargetPlan::from_profile(d.value(), s, t, rigs),
            Doc::Rigs(d) => {
                let (a, b) = rigs?;
                RetargetPlan::from_ik_retargeter(d.value(), s, t, a, b)
            }
        })
    }

    fn problems(&self) -> Vec<Diagnostic> {
        let [s, t] = &self.characters;
        let rigs = s.rig.as_deref().zip(t.rig.as_deref());
        let mut out = Vec::new();
        match &self.doc {
            Doc::Profile(d) => {
                let a = d.value();
                if let Err(m) = a.validate_structure() {
                    out.push(Diagnostic::error("retarget.invalid", m));
                }
                out.extend(a.reference_diagnostics());
                if let (Some(s), Some(t)) = (&s.skeleton, &t.skeleton) {
                    out.extend(a.diagnostics(s, t, rigs));
                }
            }
            Doc::Rigs(d) => {
                let a = d.value();
                if let Err(m) = a.validate_structure() {
                    out.push(Diagnostic::error("ikretarget.invalid", m));
                }
                out.extend(a.reference_diagnostics());
                if let Some((s, t)) = rigs {
                    out.extend(a.diagnostics(s, t));
                }
            }
        }
        out
    }
}

impl EditorModel for RetargetModel {
    fn path(&self) -> &Path {
        each!(&self.doc, d => d.path())
    }
    fn kind(&self) -> &'static str {
        match self.doc {
            Doc::Profile(_) => RetargetProfileAssetKind::KIND,
            Doc::Rigs(_) => IkRetargeterAssetKind::KIND,
        }
    }
    fn asset_id(&self) -> String {
        each!(&self.doc, d => d.value().asset_id())
    }
    fn asset_text(&self) -> Vec<u8> {
        each!(&self.doc, d => AnimAsset::to_text(d.value()).unwrap_or_default().into_bytes())
    }
    fn is_dirty(&self) -> bool {
        each!(&self.doc, d => d.is_dirty())
    }
    fn can_undo(&self) -> bool {
        each!(&self.doc, d => d.can_undo())
    }
    fn can_redo(&self) -> bool {
        each!(&self.doc, d => d.can_redo())
    }
    fn undo_label(&self) -> Option<String> {
        each!(&self.doc, d => d.undo_label())
    }
    fn redo_label(&self) -> Option<String> {
        each!(&self.doc, d => d.redo_label())
    }
    fn undo(&mut self) -> bool {
        each!(&mut self.doc, d => d.undo())
    }
    fn redo(&mut self) -> bool {
        each!(&mut self.doc, d => d.redo())
    }
    fn save(&mut self) -> anyhow::Result<SaveOutcome> {
        each!(&mut self.doc, d => d.save())
    }
    fn save_overwrite(&mut self) -> anyhow::Result<()> {
        each!(&mut self.doc, d => d.save_overwrite())
    }
    fn reload(&mut self) -> Result<(), String> {
        each!(&mut self.doc, d => d.reload())
    }
    fn changed_on_disk(&self) -> bool {
        each!(&self.doc, d => d.changed_on_disk())
    }
    fn replace_text(&mut self, label: &str, text: &str) -> Result<(), String> {
        each!(&mut self.doc, d => d.replace_text(label, text))
    }
    fn generation(&self) -> u64 {
        each!(&self.doc, d => d.generation())
    }
    /// The fields of both files; each has some of them.
    fn shared_fields() -> &'static [&'static str] {
        static ALL: std::sync::OnceLock<Vec<&str>> = std::sync::OnceLock::new();
        ALL.get_or_init(|| {
            let mut all = RetargetProfileAsset::SHARED_FIELDS.to_vec();
            all.extend(IkRetargetAsset::SHARED_FIELDS);
            all.sort_unstable();
            all.dedup();
            all
        })
    }
    fn shared_snapshot(&self) -> Option<serde_json::Value> {
        each!(&self.doc, d => d.shared_value())
    }
    fn apply_shared(&mut self, model: serde_json::Value) -> Result<bool, String> {
        each!(&mut self.doc, d => d.apply_shared(model))
    }
    fn selection_key(&self) -> String {
        format!("{:?}", self.selection)
    }
    fn validation(&self) -> Vec<Diagnostic> {
        self.problems()
    }
    fn clear_selection(&mut self) {
        self.selection = AnimSelection::None;
    }
    fn end_gesture(&mut self) {
        each!(&mut self.doc, d => d.end_gesture())
    }
    fn in_gesture(&self) -> bool {
        each!(&self.doc, d => d.in_gesture())
    }
    fn adopt_undo(&self, service: &plugin_editor_api::UndoService) {
        let id = plugin_editor_api::DocumentId::for_path(self.path());
        each!(&self.doc, d => service.adopt(&id, &d.history()));
    }
}

#[cfg(test)]
mod tests {
    use super::super::store::MemStore;
    use super::*;
    use skeletal_assets::ik_rig::{IkChain, IkGoal};

    fn rig(chains: &[(&str, bool)]) -> Arc<IkRigAsset> {
        let mut r = IkRigAsset::new("Rig", None);
        for (name, goal) in chains {
            let id = format!("goal-{name}");
            if *goal {
                r.goals.push(IkGoal {
                    id: id.clone(),
                    name: format!("{name}Goal"),
                    bone: "foot".into(),
                    position_alpha: 1.0,
                    rotation_alpha: 1.0,
                    default_offset: [0.0; 3],
                });
            }
            r.chains.push(IkChain {
                id: format!("id-{name}"),
                name: name.to_string(),
                start_bone: "thigh".into(),
                end_bone: "foot".into(),
                goal: goal.then_some(id),
            });
        }
        Arc::new(r)
    }

    fn open(file: &str) -> RetargetModel {
        let mut m = RetargetModel::open(Arc::new(MemStore::default()), Path::new(file)).unwrap();
        for c in &mut m.characters {
            c.skeleton = Some(super::super::ik_rig_model::tests::skeleton());
        }
        m
    }

    fn with_rigs(mut m: RetargetModel) -> RetargetModel {
        m.characters[0].rig = Some(rig(&[
            ("LeftArm", true),
            ("Spine", true),
            ("Tail", false),
            ("TailTip", false),
        ]));
        m.characters[1].rig = Some(rig(&[
            ("left_arm", true),
            ("Spine", false),
            ("Tails", true),
        ]));
        m
    }

    #[test]
    fn a_profile_maps_bones_or_limbs_through_the_same_table() {
        let mut m = open("a.animretarget");
        assert!(!m.by_limb());
        assert_eq!(m.lines().len(), 6, "a line for every bone");
        assert_eq!(m.match_by_name(), 6);
        m.edit_line("foot", "Follow", |l| l.from = None).unwrap();
        assert_eq!(m.line("foot").unwrap().from, None);
        assert_eq!(m.line("shin").unwrap().from.as_deref(), Some("shin"));
        let id = AssetRef::<IkRigAssetKind>::new().as_str().to_string();
        m.map_by(Some([&id, &id]));
        let mut m = with_rigs(m);
        assert!(m.by_limb());
        assert_eq!(m.match_by_name(), 2, "case and underscores are ignored");
        m.edit_line("Spine", "Amount", |l| l.amount = Some(3.0))
            .unwrap();
        assert_eq!(m.line("Spine").unwrap().amount, Some(1.0));
        assert!(m.set_rig(Side::Source, None).is_err());
        m.map_by(None);
        assert!(m.lines().iter().all(|l| l.from.is_none()));
        let Doc::Profile(d) = &m.doc else { panic!() };
        d.value().validate_structure().unwrap();
    }

    #[test]
    fn a_retargeter_plants_only_limbs_with_a_goal_and_keeps_lines_of_lost_limbs() {
        let mut m = with_rigs(open("a.ikretarget"));
        assert_eq!(m.match_by_name(), 2);
        assert!(m.line("left_arm").unwrap().plant.unwrap().enabled);
        assert!(!m.line("Spine").unwrap().plant.unwrap().enabled);
        let on = |l: &mut Line| l.plant.as_mut().unwrap().enabled = true;
        assert!(m.edit_line("Spine", "Plant", on).is_err());
        assert_eq!(m.suggestions("Tails"), ["Tail"]);
        m.edit_line("Tails", "Follow", |l| l.from = Some("Tail".into()))
            .unwrap();
        m.characters[1].rig = Some(rig(&[("Spine", false)]));
        let left: Vec<String> = m.lines().into_iter().map(|l| l.to).collect();
        assert_eq!(left[0], "Spine");
        assert_eq!(left.len(), 3, "what was set up is not hidden");
    }

    #[test]
    fn turning_a_bone_back_leaves_nothing_behind() {
        let mut m = open("a.ikretarget");
        m.set_turn(Side::Target, "shin", [0.6, 0.0, 0.0, 0.8]);
        assert!(m.has_turns(Side::Target) && !m.has_turns(Side::Source));
        assert_eq!(m.turn(Side::Target, "shin"), [0.6, 0.0, 0.0, 0.8]);
        m.set_turn(Side::Target, "shin", [0.0, 0.0, 0.0, 1.0]);
        assert!(!m.has_turns(Side::Target));
    }

    #[test]
    fn the_body_keeps_what_each_file_can_say() {
        let mut m = open("a.animretarget");
        m.edit_body("Scale", |b| {
            b.ratio = Some(RootScale::Fixed { factor: -1.0 })
        });
        assert!(matches!(m.body().ratio, Some(RootScale::Fixed { factor }) if factor > 0.0));
        assert!(m.body().scale.is_none());
        let mut m = open("a.ikretarget");
        m.edit_body("Scale", |b| b.scale = Some([0.5, 2.0]));
        assert_eq!(m.body().scale, Some([0.5, 2.0]));
        assert!(m.body().bones.is_none());
    }
}
