//! Pose Search database model: the clips that are searched and what counts
//! when poses are compared. The index built from them is derived data
//! (`compile_pose_db`), never part of the file.

use rust_i18n::t;
use std::path::Path;
use std::sync::Arc;

use skeletal_assets::diagnostics::Diagnostic;
use skeletal_assets::pose_db::{
    ChannelKind, FeatureChannel, Normalization, PoseDbAsset, PoseDbSource, PoseSource, TimeRange,
};
use skeletal_assets::skeleton::Skeleton;

use super::document::AnimDocument;
use super::selection::AnimSelection;
use super::store::DocStore;

pub struct PoseDbModel {
    pub doc: AnimDocument<PoseDbAsset>,
    pub selection: AnimSelection,
    pub skeleton: Option<Skeleton>,
    /// What building the index reported.
    pub found: Vec<Diagnostic>,
}

/// The bone a channel looks at.
pub fn bone_of(kind: &ChannelKind) -> Option<&String> {
    match kind {
        ChannelKind::BonePosition { bone }
        | ChannelKind::BoneRotation { bone }
        | ChannelKind::BoneVelocity { bone } => Some(bone),
        _ => None,
    }
}

/// Sort ranges, join those that overlap and drop empty ones.
fn tidy(ranges: &mut Vec<TimeRange>) {
    ranges.retain(|r| r.start.is_finite() && r.end.is_finite());
    ranges.iter_mut().for_each(|r| r.start = r.start.max(0.0));
    ranges.retain(|r| r.end - r.start > 1e-4);
    ranges.sort_by(|a, b| a.start.total_cmp(&b.start));
    let mut out: Vec<TimeRange> = Vec::with_capacity(ranges.len());
    for r in ranges.drain(..) {
        match out.last_mut() {
            Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
            _ => out.push(r),
        }
    }
    *ranges = out;
}

impl PoseDbModel {
    pub fn open(store: Arc<dyn DocStore>, path: &Path) -> Result<Self, String> {
        let name = path
            .file_stem()
            .map_or("Poses".into(), |n| n.to_string_lossy());
        let text = PoseDbAsset::new(name, None).to_text().unwrap_or_default();
        Ok(Self {
            doc: AnimDocument::open(store, path, &text)?,
            selection: AnimSelection::None,
            skeleton: None,
            found: Vec::new(),
        })
    }

    pub fn asset(&self) -> &PoseDbAsset {
        self.doc.value()
    }

    pub fn source(&self, id: &str) -> Option<&PoseDbSource> {
        self.asset().sources.iter().find(|s| s.id == id)
    }

    /// Search another clip too. A clip is listed once.
    pub fn add_source(&mut self, source: PoseSource) -> Result<(), String> {
        if self.asset().sources.iter().any(|s| s.source == source) {
            return Err(t!("SkeletalEditor.PoseDbModel.ThatClipIsAlreadySearched").to_string());
        }
        let id = uuid::Uuid::new_v4().to_string();
        self.selection = AnimSelection::PoseSource { id: id.clone() };
        self.doc
            .apply(&t!("SkeletalEditor.PoseDbModel.AddClip"), |a| {
                a.sources.push(PoseDbSource {
                    id,
                    source,
                    enabled: true,
                    mirrored: false,
                    looping: false,
                    exclusions: Vec::new(),
                    cost_bias: 0.0,
                })
            });
        Ok(())
    }

    /// `label` is a translation key: it names the undo step and keys the merge.
    pub fn edit_source(
        &mut self,
        id: &str,
        label: &str,
        f: impl FnOnce(&mut PoseDbSource),
    ) -> Result<(), String> {
        let shown = t!(label);
        let old = self
            .source(id)
            .cloned()
            .ok_or(t!("SkeletalEditor.PoseDbModel.ThatClipIsNoLongerListed").to_string())?;
        let mut new = old.clone();
        f(&mut new);
        if !new.cost_bias.is_finite() {
            return Err(t!("SkeletalEditor.PoseDbModel.ThatIsNotANumber").to_string());
        }
        tidy(&mut new.exclusions);
        if new != old {
            self.doc.edit(&shown, Some(&format!("{label}:{id}")), |a| {
                if let Some(s) = a.sources.iter_mut().find(|s| s.id == id) {
                    *s = new;
                }
                (true, ())
            });
        }
        Ok(())
    }

    /// Add what counts, named after what it looks at.
    pub fn add_channel(&mut self, name: &str, kind: ChannelKind) {
        let taken = |n: &str| self.asset().channels.iter().any(|c| c.name == n);
        let free = (2..).map(|i| format!("{name} {i}"));
        let name = std::iter::once(name.to_string())
            .chain(free)
            .find(|n| !taken(n))
            .expect("endless names");
        self.selection = AnimSelection::PoseChannel {
            index: self.asset().channels.len(),
        };
        self.doc
            .apply(&t!("SkeletalEditor.PoseDbModel.AddWhatMatters"), |a| {
                a.channels.push(FeatureChannel {
                    id: uuid::Uuid::new_v4().to_string(),
                    name,
                    weight: 1.0,
                    normalization: Normalization::default(),
                    kind,
                })
            });
    }

    /// `label` is a translation key: it names the undo step and keys the merge.
    pub fn edit_channel(
        &mut self,
        index: usize,
        label: &str,
        f: impl FnOnce(&mut FeatureChannel),
    ) -> Result<(), String> {
        let shown = t!(label);
        let old = self
            .asset()
            .channels
            .get(index)
            .cloned()
            .ok_or(t!("SkeletalEditor.PoseDbModel.ThatIsGone").to_string())?;
        let mut new = old.clone();
        f(&mut new);
        new.name = new.name.trim().to_string();
        let mut others = self.asset().channels.iter().enumerate();
        if new.name.is_empty() || others.any(|(i, c)| i != index && c.name == new.name) {
            return Err(t!("SkeletalEditor.PoseDbModel.ItNeedsANameOfIts").to_string());
        }
        if !new.weight.is_finite() || new.weight < 0.0 {
            return Err(t!("SkeletalEditor.PoseDbModel.AWeightIs0OrMore").to_string());
        }
        if let ChannelKind::Trajectory {
            offsets,
            position,
            facing,
            velocity,
        } = &mut new.kind
        {
            offsets.retain(|o| o.is_finite() && o.abs() > 1e-4);
            offsets.sort_by(f32::total_cmp);
            offsets.dedup();
            if offsets.is_empty() {
                return Err(t!("SkeletalEditor.PoseDbModel.ThePathNeedsAtLeastOne").to_string());
            }
            if !(*position || *facing || *velocity) {
                return Err(
                    t!("SkeletalEditor.PoseDbModel.ThePathHasToCompareSomething").to_string(),
                );
            }
        }
        if new != old {
            self.doc
                .edit(&shown, Some(&format!("{label}:{index}")), |a| {
                    a.channels[index] = new;
                    (true, ())
                });
        }
        Ok(())
    }

    pub fn delete_selected(&mut self) {
        match std::mem::replace(&mut self.selection, AnimSelection::None) {
            AnimSelection::PoseSource { id } => {
                self.doc
                    .apply(&t!("SkeletalEditor.PoseDbModel.RemoveClip"), |a| {
                        a.sources.retain(|s| s.id != id)
                    });
            }
            AnimSelection::PoseChannel { index } if index < self.asset().channels.len() => {
                self.doc
                    .apply(&t!("SkeletalEditor.PoseDbModel.RemoveWhatMatters"), |a| {
                        a.channels.remove(index);
                    });
            }
            _ => {}
        }
    }

    /// Change the name, how poses are sampled, or how matches are played.
    /// `label` is a translation key: it names the undo step and keys the merge.
    pub fn edit_settings(
        &mut self,
        label: &str,
        f: impl FnOnce(&mut PoseDbAsset),
    ) -> Result<(), String> {
        let shown = t!(label);
        let mut new = self.asset().clone();
        f(&mut new);
        new.name = new.name.trim().to_string();
        new.sampling.interval = new.sampling.interval.clamp(1.0 / 240.0, 1.0);
        new.sampling.end_margin = new.sampling.end_margin.max(0.0);
        new.search.blend_time = new.search.blend_time.max(0.0);
        new.search.continuing_pose_bias = new.search.continuing_pose_bias.max(0.0);
        new.validate_structure()?;
        if new.name.is_empty() {
            return Err(t!("SkeletalEditor.PoseDbModel.ItNeedsAName").to_string());
        }
        self.doc.edit(&shown, Some(label), |a| {
            *a = new;
            (true, ())
        });
        Ok(())
    }

    pub fn validation(&self) -> Vec<Diagnostic> {
        let mut out = Vec::new();
        if let Err(m) = self.asset().validate_structure() {
            out.push(Diagnostic::error("posedb.invalid", m));
        }
        out.extend(self.asset().reference_diagnostics());
        if let Some(sk) = &self.skeleton {
            out.extend(self.asset().diagnostics(sk));
        }
        // Building says some of the same things.
        for d in &self.found {
            if !out
                .iter()
                .any(|o| o.code == d.code && o.location == d.location)
            {
                out.push(d.clone());
            }
        }
        out
    }
}

crate::editor_model!(
    PoseDbModel,
    <pulsar_reflection::PoseDatabaseAssetKind as pulsar_reflection::AssetKind>::KIND
);

#[cfg(test)]
mod tests {
    use super::super::store::MemStore;
    use super::*;
    use pulsar_reflection::AssetRef;

    fn model() -> PoseDbModel {
        PoseDbModel::open(Arc::new(MemStore::default()), Path::new("d.posedb")).unwrap()
    }

    #[test]
    fn a_clip_is_listed_once_and_its_cut_out_parts_stay_tidy() {
        let mut m = model();
        let walk = PoseSource::Sequence {
            sequence: AssetRef::new(),
        };
        m.add_source(walk.clone()).unwrap();
        assert!(m.add_source(walk).is_err());
        let id = m.asset().sources[0].id.clone();
        let range = |start, end| TimeRange { start, end };
        m.edit_source(&id, "Leave out", |s| {
            s.exclusions = vec![
                range(0.5, 0.7),
                range(-1.0, 0.1),
                range(0.6, 0.9),
                range(0.3, 0.3),
            ];
        })
        .unwrap();
        assert_eq!(
            m.source(&id).unwrap().exclusions,
            [range(0.0, 0.1), range(0.5, 0.9)]
        );
        assert!(m
            .edit_source(&id, "Avoid", |s| s.cost_bias = f32::NAN)
            .is_err());
        m.delete_selected();
        assert!(m.asset().sources.is_empty());
        m.asset().validate_structure().unwrap();
    }

    #[test]
    fn channels_keep_their_own_names_and_paths_stay_sorted() {
        let mut m = model();
        m.add_channel("Cycle", ChannelKind::Phase);
        m.add_channel("Cycle", ChannelKind::Phase);
        assert_eq!(m.asset().channels[1].name, "Cycle 2");
        assert!(m
            .edit_channel(1, "Rename", |c| c.name = "Cycle".into())
            .is_err());
        assert!(m.edit_channel(1, "Weight", |c| c.weight = -1.0).is_err());
        let path = |offsets: &[f32], position| ChannelKind::Trajectory {
            offsets: offsets.to_vec(),
            position,
            facing: false,
            velocity: false,
        };
        m.edit_channel(1, "Path", |c| c.kind = path(&[0.4, 0.0, 0.2, 0.4], true))
            .unwrap();
        assert_eq!(m.asset().channels[1].kind, path(&[0.2, 0.4], true));
        assert!(m
            .edit_channel(1, "Path", |c| c.kind = path(&[0.4], false))
            .is_err());
        m.asset().validate_structure().unwrap();
    }

    #[test]
    fn settings_are_kept_in_range() {
        let mut m = model();
        m.edit_settings("Sampling", |a| a.sampling.interval = 0.0)
            .unwrap();
        assert!(m.asset().sampling.interval > 0.0);
        assert!(m.edit_settings("Rename", |a| a.name = " ".into()).is_err());
    }
}
