//! IK Rig editor model. The file keeps a limb as three things that point at
//! each other: a chain of bones, the goal that pulls it and the solver that
//! bends it. Here they are one [`Limb`], and an edit makes the parts it needs.

use rust_i18n::t;
use std::path::Path;
use std::sync::Arc;

use skeletal_assets::diagnostics::Diagnostic;
use skeletal_assets::ik_rig::{
    IkChain, IkGoal, IkRigAsset, IkSolver, JointLimit, PoleSettings, SolverKind,
};
use skeletal_assets::skeleton::Skeleton;

use super::document::AnimDocument;
use super::selection::AnimSelection;
use super::store::DocStore;

/// "RightArm" as "Right Arm".
pub fn words(name: &str) -> String {
    let mut out = String::new();
    let mut before = ' ';
    let mut rest = name.chars().peekable();
    while let Some(c) = rest.next() {
        // "FootLPosition": a word starts after a small letter, and at the last
        // capital of a run.
        let starts = before.is_uppercase() && rest.peek().is_some_and(|n| n.is_lowercase());
        if c.is_uppercase() && (before.is_lowercase() || starts) {
            out.push(' ');
        }
        out.push(if c == '_' { ' ' } else { c });
        before = c;
    }
    out
}

/// "right arm" as "RightArm": names in the file have no spaces.
fn joined(text: &str) -> String {
    let mut out = String::new();
    let mut start = true;
    for c in text.chars() {
        if !(c.is_ascii_alphanumeric() || c == '_') {
            start = true;
            continue;
        }
        if out.is_empty() && c.is_ascii_digit() {
            out.push('_');
        }
        if start {
            out.extend(c.to_uppercase());
        } else {
            out.push(c);
        }
        start = false;
    }
    out
}

fn unique(name: String, taken: impl Fn(&str) -> bool) -> String {
    if !taken(&name) {
        return name;
    }
    (2..)
        .map(|i| format!("{name}{i}"))
        .find(|n| !taken(n))
        .unwrap_or(name)
}

fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Which side of the body a bone's name says it is on.
fn side(name: &str) -> &'static str {
    let ends = |s: char| {
        ["_", ".", " ", "-"]
            .iter()
            .any(|sep| name.ends_with(&format!("{sep}{s}")))
    };
    if name.contains("left") || ends('l') {
        "Left"
    } else if name.contains("right") || ends('r') {
        "Right"
    } else {
        ""
    }
}

/// The limb that ends in a bone called this.
fn limb_name(bone: &str) -> Option<String> {
    let name = bone.to_lowercase();
    let has = |all: &[&str]| all.iter().any(|w| name.contains(w));
    let part = if has(&["hand", "wrist"]) {
        "Arm"
    } else if has(&["foot", "ankle"]) {
        "Leg"
    } else if has(&["head"]) {
        return Some("Spine".into());
    } else {
        return None;
    };
    Some(format!("{}{part}", side(&name)))
}

/// A chain with what drives it, in the order limbs are solved.
#[derive(Clone, Copy)]
pub struct Limb<'a> {
    /// The solver's id, or the chain's while nothing solves it.
    pub key: &'a str,
    pub chain: &'a IkChain,
    pub goal: Option<&'a IkGoal>,
    pub solver: Option<&'a IkSolver>,
}

impl Limb<'_> {
    pub fn on(&self) -> bool {
        self.solver.is_some_and(|s| s.enabled)
    }
    pub fn two_bone(&self) -> bool {
        matches!(
            self.solver,
            Some(IkSolver {
                kind: SolverKind::TwoBone { .. },
                ..
            })
        )
    }
    /// How strongly the end takes the goal's rotation.
    pub fn rotation(&self) -> f32 {
        let takes = self.solver.is_some_and(|s| match s.kind {
            SolverKind::TwoBone {
                take_goal_rotation, ..
            }
            | SolverKind::Fabrik {
                take_goal_rotation, ..
            } => take_goal_rotation,
        });
        self.goal
            .filter(|_| takes)
            .map_or(0.0, |g| g.rotation_alpha)
    }
}

fn limbs(a: &IkRigAsset) -> Vec<Limb<'_>> {
    let goal = |id: Option<&str>| a.goals.iter().find(|g| Some(g.id.as_str()) == id);
    let solved = a.solvers.iter().filter_map(|s| {
        Some(Limb {
            key: &s.id,
            chain: a.chains.iter().find(|c| c.id == s.kind.chain())?,
            goal: goal(Some(s.kind.goal())),
            solver: Some(s),
        })
    });
    let loose = a.chains.iter().filter_map(|c| {
        let used = a.solvers.iter().any(|s| s.kind.chain() == c.id);
        (!used).then(|| Limb {
            key: &c.id,
            chain: c,
            goal: goal(c.goal.as_deref()),
            solver: None,
        })
    });
    solved.chain(loose).collect()
}

fn solver_kind(two_bone: bool, chain: &str, goal: &str) -> SolverKind {
    let (chain, goal) = (chain.to_string(), goal.to_string());
    if two_bone {
        SolverKind::TwoBone {
            chain,
            goal,
            pole: None,
            allow_stretch: false,
            max_stretch: 1.25,
            take_goal_rotation: false,
        }
    } else {
        SolverKind::Fabrik {
            chain,
            goal,
            precision: 0.001,
            max_iterations: 10,
            respect_joint_limits: true,
            take_goal_rotation: false,
        }
    }
}

/// Places of a limb's chain, goal and solver.
struct Parts {
    chain: usize,
    goal: usize,
    solver: usize,
}

/// Find a limb's parts, making the goal and solver it lacks. A solver made
/// here takes the chain's id as its own, so that the limb keeps its key.
fn parts(a: &mut IkRigAsset, key: &str, bones: Option<usize>) -> Option<Parts> {
    if let Some(solver) = a.solvers.iter().position(|s| s.id == key) {
        let kind = &a.solvers[solver].kind;
        return Some(Parts {
            chain: a.chains.iter().position(|c| c.id == kind.chain())?,
            goal: a.goals.iter().position(|g| g.id == kind.goal())?,
            solver,
        });
    }
    let chain = a.chains.iter().position(|c| c.id == key)?;
    let c = a.chains[chain].clone();
    let goal = c
        .goal
        .and_then(|id| a.goals.iter().position(|g| g.id == id));
    let goal = goal.unwrap_or_else(|| {
        let name = unique(format!("{}Goal", c.name), |n| {
            a.goals.iter().any(|g| g.name == n)
        });
        a.goals.push(IkGoal {
            id: new_id(),
            name,
            bone: c.end_bone.clone(),
            position_alpha: 1.0,
            rotation_alpha: 1.0,
            default_offset: [0.0; 3],
        });
        a.goals.len() - 1
    });
    a.chains[chain].goal = Some(a.goals[goal].id.clone());
    a.solvers.push(IkSolver {
        id: c.id.clone(),
        name: c.name,
        enabled: true,
        kind: solver_kind(bones == Some(3), &c.id, &a.goals[goal].id),
    });
    Some(Parts {
        chain,
        goal,
        solver: a.solvers.len() - 1,
    })
}

pub struct IkRigModel {
    pub doc: AnimDocument<IkRigAsset>,
    pub selection: AnimSelection,
    pub skeleton: Option<Skeleton>,
}

impl IkRigModel {
    pub fn open(store: Arc<dyn DocStore>, path: &Path, default_text: &str) -> Result<Self, String> {
        let doc = AnimDocument::<IkRigAsset>::open(store, path, default_text)?;
        Ok(Self {
            doc,
            selection: AnimSelection::None,
            skeleton: None,
        })
    }

    pub fn asset(&self) -> &IkRigAsset {
        self.doc.value()
    }

    pub fn limbs(&self) -> Vec<Limb<'_>> {
        limbs(self.asset())
    }

    pub fn limb(&self, key: &str) -> Option<Limb<'_>> {
        self.limbs().into_iter().find(|l| l.key == key)
    }

    pub fn picked(&self) -> Option<Limb<'_>> {
        match &self.selection {
            AnimSelection::IkLimb { id } => self.limb(id),
            _ => None,
        }
    }

    pub fn pick(&mut self, key: &str) {
        self.selection = AnimSelection::IkLimb { id: key.into() };
    }

    /// The limb's bones from start to end; none if the ends are not on a line.
    pub fn bones(&self, chain: &IkChain) -> Vec<String> {
        let sk = self.skeleton.as_ref();
        sk.and_then(|sk| self.asset().chain_bones(sk, chain))
            .unwrap_or_default()
    }

    /// `a` and `b` ordered from the body outwards, and how many bones that is.
    pub fn line(&self, a: &str, b: &str) -> Result<(String, String, usize), String> {
        let sk = self
            .skeleton
            .as_ref()
            .ok_or(t!("SkeletalEditor.IkRigModel.TheRigHasNoSkeletonYet").to_string())?;
        let count = |start: &str, end: &str| {
            let probe = IkChain {
                id: String::new(),
                name: String::new(),
                start_bone: start.into(),
                end_bone: end.into(),
                goal: None,
            };
            Some(self.asset().chain_bones(sk, &probe)?.len()).filter(|n| *n > 1)
        };
        if let Some(n) = count(a, b) {
            Ok((a.into(), b.into(), n))
        } else if let Some(n) = count(b, a) {
            Ok((b.into(), a.into(), n))
        } else {
            Err(t!("SkeletalEditor.IkRigModel.ThoseBonesAreNotOnOne").to_string())
        }
    }

    fn bone_name(&self, id: &str) -> String {
        let bone = self.skeleton.as_ref().and_then(|s| s.bone(id));
        bone.map_or(id.to_string(), |b| b.name.clone())
    }

    fn count(&self, key: &str) -> Option<usize> {
        Some(self.bones(self.limb(key)?.chain).len())
    }

    /// Edit a limb with all its parts in place.
    fn edit_limb(
        &mut self,
        label: &str,
        merge: Option<&str>,
        key: &str,
        f: impl FnOnce(&mut IkRigAsset, Parts),
    ) -> Result<(), String> {
        let bones = self
            .count(key)
            .ok_or(t!("SkeletalEditor.IkRigModel.ThatLimbIsGone").to_string())?;
        let merge = merge.map(|m| format!("{m}:{key}"));
        let done = self.doc.edit(label, merge.as_deref(), |a| {
            let Some(p) = parts(a, key, Some(bones)) else {
                return (false, false);
            };
            f(a, p);
            (true, true)
        });
        done.then_some(())
            .ok_or_else(|| t!("SkeletalEditor.IkRigModel.ThatLimbHasNoGoalIn").to_string())
    }

    // ---- limbs ------------------------------------------------------------

    /// Add a limb between two bones, given in either order.
    pub fn add_limb(&mut self, a: &str, b: &str) -> Result<(), String> {
        let (start, end, count) = self.line(a, b)?;
        let bone = self.bone_name(&end);
        let name = limb_name(&bone).unwrap_or_else(|| joined(&bone));
        let name = unique(name, |n| self.asset().chain(n).is_some());
        let id = new_id();
        self.doc
            .apply(&t!("SkeletalEditor.IkRigModel.AddLimb"), |a| {
                a.chains.push(IkChain {
                    id: id.clone(),
                    name,
                    start_bone: start,
                    end_bone: end,
                    goal: None,
                });
                parts(a, &id, Some(count));
            });
        self.pick(&id);
        Ok(())
    }

    /// Add the arms, legs and spine the bones' names tell of, where no limb
    /// ends there yet. Returns how many were added.
    pub fn detect(&mut self) -> Result<usize, String> {
        let sk = self
            .skeleton
            .as_ref()
            .ok_or(t!("SkeletalEditor.IkRigModel.TheRigHasNoSkeletonYet").to_string())?;
        let parent = |id: &str| sk.bone(id).and_then(|b| b.parent.clone());
        let mut found: Vec<(String, String, String)> = Vec::new();
        for (bone, _) in sk.depth_first() {
            let Some(name) = limb_name(&bone.name) else {
                continue;
            };
            // A hand's fingers may be named after the hand; the hand comes first.
            if found.iter().any(|f| f.0 == name) {
                continue;
            }
            let start = if name == "Spine" {
                let mut up = parent(&bone.id);
                let mut first = None;
                while let Some(id) = up {
                    if self.bone_name(&id).to_lowercase().contains("spine") {
                        first = Some(id.clone());
                    }
                    up = parent(&id);
                }
                first
            } else {
                parent(&bone.id).and_then(|id| parent(&id))
            };
            if let Some(start) = start {
                found.push((name, start, bone.id.clone()));
            }
        }
        found.retain(|f| !self.asset().chains.iter().any(|c| c.end_bone == f.2));
        let count = found.len();
        let before = self.doc.begin_group();
        let added = found
            .iter()
            .try_for_each(|(_, start, end)| self.add_limb(start, end));
        self.doc.end_group(
            before,
            &t!("SkeletalEditor.IkRigModel.DetectLimbs"),
            added.is_ok(),
        );
        added.map(|()| count)
    }

    pub fn rename_limb(&mut self, key: &str, text: &str) -> Result<(), String> {
        let name = joined(text);
        let limb = self
            .limb(key)
            .ok_or(t!("SkeletalEditor.IkRigModel.ThatLimbIsGone").to_string())?;
        if name.is_empty() || name == limb.chain.name {
            return Ok(());
        }
        if self.asset().chain(&name).is_some() {
            return Err(t!(
                "SkeletalEditor.IkRigModel.ThereIsAlreadyALimbCalled",
                name = words(&name)
            )
            .to_string());
        }
        self.edit_limb(
            &t!("SkeletalEditor.IkRigModel.RenameLimb"),
            None,
            key,
            |a, p| {
                a.solvers[p.solver].name = name.clone();
                a.chains[p.chain].name = name;
            },
        )
    }

    /// Graphs reach a goal by this name.
    pub fn rename_goal(&mut self, key: &str, text: &str) -> Result<(), String> {
        let name = joined(text);
        let limb = self
            .limb(key)
            .ok_or(t!("SkeletalEditor.IkRigModel.ThatLimbIsGone").to_string())?;
        if name.is_empty() || limb.goal.is_some_and(|g| g.name == name) {
            return Ok(());
        }
        if self.asset().goals.iter().any(|g| g.name == name) {
            return Err(t!(
                "SkeletalEditor.IkRigModel.ThereIsAlreadyAGoalCalled",
                name = name
            )
            .to_string());
        }
        self.edit_limb(
            &t!("SkeletalEditor.IkRigModel.RenameGoal"),
            None,
            key,
            |a, p| a.goals[p.goal].name = name,
        )
    }

    /// Put the limb between two other bones. Its goal moves along, and a limb
    /// that no longer has three bones is solved as a chain.
    pub fn set_ends(&mut self, key: &str, a: &str, b: &str) -> Result<(), String> {
        let (start, end, count) = self.line(a, b)?;
        self.edit_limb(
            &t!("SkeletalEditor.IkRigModel.SetLimbBones"),
            None,
            key,
            |a, p| {
                a.goals[p.goal].bone = end.clone();
                let chain = &mut a.chains[p.chain];
                (chain.start_bone, chain.end_bone) = (start, end);
                let solver = &mut a.solvers[p.solver].kind;
                if count != 3 && matches!(solver, SolverKind::TwoBone { .. }) {
                    *solver = solver_kind(false, solver.chain(), solver.goal());
                }
            },
        )
    }

    pub fn set_method(&mut self, key: &str, two_bone: bool) -> Result<(), String> {
        let limb = self
            .limb(key)
            .ok_or(t!("SkeletalEditor.IkRigModel.ThatLimbIsGone").to_string())?;
        if limb.solver.is_some() && limb.two_bone() == two_bone {
            return Ok(());
        }
        let count = self.bones(limb.chain).len();
        if two_bone && count != 3 {
            return Err(t!(
                "SkeletalEditor.IkRigModel.TwoBoneNeedsExactlyThreeBones",
                count = count
            )
            .to_string());
        }
        let turns = limb.rotation() > 0.0;
        self.edit_limb(
            &t!("SkeletalEditor.IkRigModel.SetSolver"),
            None,
            key,
            |a, p| {
                let kind = &mut a.solvers[p.solver].kind;
                *kind = solver_kind(two_bone, kind.chain(), kind.goal());
                take_rotation(kind, turns);
            },
        )
    }

    pub fn set_on(&mut self, key: &str, on: bool) -> Result<(), String> {
        self.edit_limb(
            &if on {
                t!("SkeletalEditor.IkRigModel.SolveLimb").to_string()
            } else {
                t!("SkeletalEditor.IkRigModel.SkipLimb").to_string()
            },
            None,
            key,
            |a, p| a.solvers[p.solver].enabled = on,
        )
    }

    pub fn set_position(&mut self, key: &str, v: f32) -> Result<(), String> {
        self.edit_limb(
            &t!("SkeletalEditor.IkRigModel.SetPositionStrength"),
            Some("position"),
            key,
            |a, p| a.goals[p.goal].position_alpha = v.clamp(0.0, 1.0),
        )
    }

    pub fn set_rotation(&mut self, key: &str, v: f32) -> Result<(), String> {
        self.edit_limb(
            &t!("SkeletalEditor.IkRigModel.SetRotationStrength"),
            Some("rotation"),
            key,
            |a, p| {
                a.goals[p.goal].rotation_alpha = v.clamp(0.0, 1.0);
                take_rotation(&mut a.solvers[p.solver].kind, v > 0.0);
            },
        )
    }

    /// Where the goal rests, from its bone, while nothing drives it.
    pub fn set_rest(&mut self, key: &str, offset: [f32; 3]) -> Result<(), String> {
        self.edit_limb(
            &t!("SkeletalEditor.IkRigModel.SetRestingOffset"),
            Some("rest"),
            key,
            |a, p| a.goals[p.goal].default_offset = offset,
        )
    }

    pub fn set_pole(&mut self, key: &str, to: Option<PoleSettings>) -> Result<(), String> {
        self.edit_limb(
            &t!("SkeletalEditor.IkRigModel.SetBendDirection"),
            None,
            key,
            |a, p| {
                if let SolverKind::TwoBone { pole, .. } = &mut a.solvers[p.solver].kind {
                    *pole = to;
                }
            },
        )
    }

    /// How far the limb may stretch: 1 is not at all.
    pub fn set_stretch(&mut self, key: &str, to: Option<f32>) -> Result<(), String> {
        self.edit_limb(
            &t!("SkeletalEditor.IkRigModel.SetStretch"),
            Some("stretch"),
            key,
            |a, p| {
                if let SolverKind::TwoBone {
                    allow_stretch,
                    max_stretch,
                    ..
                } = &mut a.solvers[p.solver].kind
                {
                    *allow_stretch = to.is_some();
                    *max_stretch = to.unwrap_or(*max_stretch).max(1.0);
                }
            },
        )
    }

    pub fn set_limits_kept(&mut self, key: &str, on: bool) -> Result<(), String> {
        self.edit_limb(
            &t!("SkeletalEditor.IkRigModel.RespectRotationLimits"),
            None,
            key,
            |a, p| {
                if let SolverKind::Fabrik {
                    respect_joint_limits,
                    ..
                } = &mut a.solvers[p.solver].kind
                {
                    *respect_joint_limits = on;
                }
            },
        )
    }

    /// Solve the limb at place `from` at place `to` instead.
    pub fn reorder(&mut self, from: usize, to: usize) {
        let order: Vec<String> = self.limbs().iter().map(|l| l.key.to_string()).collect();
        if from == to || from >= order.len() || to >= order.len() {
            return;
        }
        self.doc
            .apply(&t!("SkeletalEditor.IkRigModel.ReorderLimbs"), |a| {
                // Limbs nothing solves yet come last; they need a place in the list.
                for key in &order {
                    parts(a, key, None);
                }
                let solver = a.solvers.remove(from);
                a.solvers.insert(to, solver);
            });
    }

    /// Delete a limb, with its goal unless something else follows it.
    pub fn delete_limb(&mut self, key: &str) -> Result<(), String> {
        let limb = self
            .limb(key)
            .ok_or(t!("SkeletalEditor.IkRigModel.ThatLimbIsGone").to_string())?;
        let (key, chain) = (key.to_string(), limb.chain.id.clone());
        let goal = limb.goal.map(|g| g.id.clone());
        self.doc
            .apply(&t!("SkeletalEditor.IkRigModel.DeleteLimb"), |a| {
                a.solvers.retain(|s| s.id != key);
                if !a.solvers.iter().any(|s| s.kind.chain() == chain) {
                    a.chains.retain(|c| c.id != chain);
                }
                let used = a
                    .solvers
                    .iter()
                    .any(|s| Some(s.kind.goal()) == goal.as_deref())
                    || a.chains.iter().any(|c| c.goal == goal);
                if !used {
                    a.goals.retain(|g| Some(&g.id) != goal.as_ref());
                }
            });
        self.selection = AnimSelection::None;
        Ok(())
    }

    // ---- bones ------------------------------------------------------------

    pub fn limit(&self, bone: &str) -> Option<&JointLimit> {
        self.asset().joint_limits.iter().find(|l| l.bone == bone)
    }

    /// Limit a bone's rotation in degrees about its axes, or free it.
    pub fn set_limit(&mut self, bone: &str, to: Option<([f32; 3], [f32; 3])>) {
        let merge = to.is_some().then(|| format!("limit:{bone}"));
        self.doc.edit(
            &t!("SkeletalEditor.IkRigModel.SetRotationLimit"),
            merge.as_deref(),
            |a| {
                let at = a.joint_limits.iter().position(|l| l.bone == bone);
                match (to, at) {
                    (Some((min, max)), at) => {
                        let limit = JointLimit {
                            bone: bone.to_string(),
                            min_degrees: [0, 1, 2].map(|i| min[i].min(max[i])),
                            max_degrees: [0, 1, 2].map(|i| min[i].max(max[i])),
                        };
                        match at {
                            Some(i) => a.joint_limits[i] = limit,
                            None => a.joint_limits.push(limit),
                        }
                    }
                    (None, Some(i)) => drop(a.joint_limits.remove(i)),
                    (None, None) => return (false, ()),
                }
                (true, ())
            },
        );
    }

    /// The bone whose movement is the whole character's.
    pub fn set_root(&mut self, bone: Option<&str>) {
        let bone = bone.map(str::to_string);
        self.doc
            .edit(&t!("SkeletalEditor.IkRigModel.SetBodyRoot"), None, |a| {
                let changed = a.retarget_root != bone;
                a.retarget_root = bone;
                (changed, ())
            });
    }

    pub fn rename(&mut self, name: &str) {
        let name = name.trim().to_string();
        self.doc
            .edit(&t!("SkeletalEditor.IkRigModel.Rename"), None, |a| {
                let changed = !name.is_empty() && a.name != name;
                if changed {
                    a.name = name;
                }
                (changed, ())
            });
    }

    pub fn validation(&self) -> Vec<Diagnostic> {
        let mut out = Vec::new();
        if let Err(message) = self.asset().validate_structure() {
            out.push(Diagnostic::error("ikrig.invalid", message));
        }
        out.extend(self.asset().reference_diagnostics());
        if let Some(sk) = &self.skeleton {
            out.extend(self.asset().diagnostics(sk));
        }
        out
    }
}

fn take_rotation(kind: &mut SolverKind, on: bool) {
    match kind {
        SolverKind::TwoBone {
            take_goal_rotation, ..
        }
        | SolverKind::Fabrik {
            take_goal_rotation, ..
        } => *take_goal_rotation = on,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::super::store::MemStore;
    use super::*;
    use skeletal_assets::skeleton::Bone;

    fn bones(all: &[(&str, Option<&str>)]) -> Skeleton {
        let mut s = Skeleton::default();
        for (id, parent) in all {
            s.add_bone(Bone {
                id: id.to_string(),
                name: id.to_string(),
                parent: parent.map(Into::into),
                bind_transform: Default::default(),
            })
            .unwrap();
        }
        s
    }

    /// root > pelvis > thigh > shin > foot, and root > spine
    pub fn skeleton() -> Skeleton {
        bones(&[
            ("root", None),
            ("pelvis", Some("root")),
            ("thigh", Some("pelvis")),
            ("shin", Some("thigh")),
            ("foot", Some("shin")),
            ("spine", Some("root")),
        ])
    }

    fn model() -> IkRigModel {
        let text = IkRigAsset::new("Rig", None).to_text().unwrap();
        let store = Arc::new(MemStore::default());
        let mut m = IkRigModel::open(store, Path::new("r.ikrig"), &text).unwrap();
        m.skeleton = Some(skeleton());
        m
    }

    fn key(m: &IkRigModel, i: usize) -> String {
        m.limbs()[i].key.to_string()
    }

    #[test]
    fn a_limb_is_made_whole_in_one_step_whichever_end_is_picked_first() {
        let mut m = model();
        m.add_limb("foot", "thigh").unwrap();
        let limb = m.picked().expect("the new limb is selected");
        assert_eq!(
            (&*limb.chain.start_bone, &*limb.chain.end_bone),
            ("thigh", "foot")
        );
        assert_eq!(limb.chain.name, "Leg");
        assert_eq!(limb.goal.unwrap().bone, "foot");
        assert!(limb.two_bone() && limb.on());
        assert!(m.asset().validate_structure().is_ok());
        assert!(m.add_limb("foot", "spine").is_err());
        assert!(m.add_limb("foot", "foot").is_err());
        m.doc.undo();
        assert!(m.limbs().is_empty() && m.asset().goals.is_empty());
    }

    #[test]
    fn a_chain_without_goal_or_solver_gets_them_when_an_edit_needs_them() {
        let mut m = model();
        m.doc.apply("file", |a| {
            a.chains.push(IkChain {
                id: "c".into(),
                name: "Leg".into(),
                start_bone: "thigh".into(),
                end_bone: "foot".into(),
                goal: None,
            })
        });
        assert!(!m.limbs()[0].on());
        m.pick("c");
        m.set_position("c", 0.5).unwrap();
        let limb = m.picked().expect("the limb keeps its key");
        assert_eq!(limb.goal.unwrap().position_alpha, 0.5);
        assert!(limb.on());
        m.set_rotation("c", 0.25).unwrap();
        assert_eq!(m.limb("c").unwrap().rotation(), 0.25);
        m.set_rotation("c", 0.0).unwrap();
        assert_eq!(m.limb("c").unwrap().rotation(), 0.0);
    }

    #[test]
    fn moving_an_end_takes_the_goal_along_and_picks_a_solver_that_can() {
        let mut m = model();
        m.add_limb("thigh", "foot").unwrap();
        let k = key(&m, 0);
        m.set_ends(&k, "pelvis", "foot").unwrap();
        assert!(!m.limb(&k).unwrap().two_bone());
        assert!(m.set_method(&k, true).is_err(), "four bones");
        m.set_ends(&k, "pelvis", "shin").unwrap();
        assert_eq!(m.limb(&k).unwrap().goal.unwrap().bone, "shin");
        m.set_method(&k, true).unwrap();
        assert!(m.limb(&k).unwrap().two_bone());
        assert!(m.validation().iter().all(|d| d.code == "ikrig.no_skeleton"));
    }

    #[test]
    fn limbs_reorder_and_delete_with_what_only_they_use() {
        let mut m = model();
        m.add_limb("thigh", "foot").unwrap();
        m.add_limb("root", "spine").unwrap();
        let (leg, spine) = (key(&m, 0), key(&m, 1));
        m.reorder(1, 0);
        assert_eq!((key(&m, 0), key(&m, 1)), (spine.clone(), leg.clone()));
        m.reorder(0, 9);
        assert_eq!(key(&m, 0), spine);
        m.delete_limb(&leg).unwrap();
        assert_eq!((m.asset().goals.len(), m.asset().chains.len()), (1, 1));
        assert!(m.delete_limb(&leg).is_err());
    }

    #[test]
    fn names_are_shown_as_words_and_kept_joined() {
        assert_eq!(words("RightArm"), "Right Arm");
        assert_eq!(joined("right arm 2"), "RightArm2");
        assert_eq!(joined("3rd leg"), "_3rdLeg");
        let mut m = model();
        m.add_limb("thigh", "foot").unwrap();
        m.add_limb("pelvis", "foot").unwrap();
        assert_eq!(m.limbs()[1].chain.name, "Leg2");
        let k = key(&m, 0);
        assert!(m.rename_limb(&k, "leg2").is_err());
        m.rename_limb(&k, "back leg").unwrap();
        assert_eq!(m.limb(&k).unwrap().chain.name, "BackLeg");
    }

    #[test]
    fn limbs_are_found_by_the_names_of_their_ends() {
        let mut m = model();
        m.skeleton = Some(bones(&[
            ("hips", None),
            ("spine", Some("hips")),
            ("chest", Some("spine")),
            ("Head", Some("chest")),
            ("arm_l", Some("chest")),
            ("elbow_l", Some("arm_l")),
            ("hand_l", Some("elbow_l")),
            ("hand_thumb_l", Some("hand_l")),
            ("RightUpLeg", Some("hips")),
            ("RightLeg", Some("RightUpLeg")),
            ("RightFoot", Some("RightLeg")),
        ]));
        assert_eq!(m.detect(), Ok(3));
        let found: Vec<_> = m
            .limbs()
            .iter()
            .map(|l| (l.chain.name.clone(), l.chain.start_bone.clone()))
            .collect();
        assert_eq!(
            found,
            [
                ("Spine", "spine"),
                ("LeftArm", "arm_l"),
                ("RightLeg", "RightUpLeg")
            ]
            .map(|(a, b)| (a.to_string(), b.to_string()))
        );
        assert_eq!(m.detect(), Ok(0), "once is enough");
        m.doc.undo();
        assert!(m.limbs().is_empty(), "one undo step");
    }

    #[test]
    fn limits_keep_their_order_and_the_root_can_be_cleared() {
        let mut m = model();
        m.set_limit("shin", Some(([10.0, 0.0, 0.0], [-90.0, 0.0, 0.0])));
        assert_eq!(m.limit("shin").unwrap().min_degrees[0], -90.0);
        m.set_limit("shin", None);
        assert!(m.limit("shin").is_none());
        m.set_root(Some("pelvis"));
        m.set_root(None);
        assert_eq!(m.asset().retarget_root, None);
    }
}
