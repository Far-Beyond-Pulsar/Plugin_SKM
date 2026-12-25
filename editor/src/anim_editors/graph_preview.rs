//! The Animation Graph editor's live preview: the open graph compiled by the
//! real compiler and run by a real `AnimInstance`, on a transient instance that
//! lives only in the editor. Parameters are set the way a component sets them;
//! the pose, state-machine trace, curves and root motion are what the runtime
//! reports. Nothing here is written to the asset, and scrubbing uses the
//! runtime's `Scrub` mode so no gameplay events are produced.

use rust_i18n::t;
use std::any::Any;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use pulsar_reflection::{
    AnimationGraphAssetKind, AnimationMontageAssetKind, AnimationSequenceAssetKind, AssetKind,
    BlendSpaceAssetKind, IkRetargeterAssetKind, IkRigAssetKind, PoseDatabaseAssetKind,
    RetargetProfileAssetKind, SkeletonAssetKind,
};
use serde_json::Value;
use skeletal_assets::anim_graph::catalogue::ParamType;
use skeletal_assets::anim_graph::AnimationGraphAsset;
use skeletal_assets::assets::{AnimSeqAsset, SkeletonAsset};
use skeletal_assets::blend_space::BlendSpaceAsset;
use skeletal_assets::diagnostics::{has_errors, Diagnostic};
use skeletal_assets::ik_retarget::IkRetargetAsset;
use skeletal_assets::ik_rig::IkRigAsset;
use skeletal_assets::montage::AnimationMontageAsset;
use skeletal_assets::pose_db::{self, PoseDbAsset};
use skeletal_assets::retarget::RetargetProfileAsset;
use skeletal_assets::runtime::anim_instance::{AnimInstance, TimeStep, UpdateMode};
use skeletal_assets::runtime::graph::compile::{compile_graph, AssetSource};
use skeletal_assets::runtime::graph::machine::Live;
use skeletal_assets::runtime::graph::Value as RuntimeValue;
use skeletal_assets::runtime::pose::Pose;

use super::refs::ProjectRefIndex;
use crate::core::asset_index;
type Loaded = Option<Arc<dyn Any + Send + Sync>>;

/// Loads the assets a graph references from the project, caching each by id.
pub struct ProjectAssets {
    root: PathBuf,
    /// With the revision that was read: an asset that changed, or that was
    /// missing and now exists, is read again.
    cache: Mutex<HashMap<(String, String), (u64, Loaded)>>,
}

impl ProjectAssets {
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            cache: Mutex::new(HashMap::new()),
        }
    }

    /// An empty cache of the same project, to read into off the UI thread and
    /// [`adopt`](Self::adopt) back.
    pub fn fork(&self) -> Self {
        Self::new(&self.root)
    }

    /// Take over what `other` read.
    pub fn adopt(&self, other: Self) {
        let read = other.cache.into_inner().unwrap_or_else(|e| e.into_inner());
        if let Ok(mut cache) = self.cache.lock() {
            cache.extend(read);
        }
    }

    /// Whether asking for `(kind, id)` is answered from memory.
    pub fn is_read(&self, kind: &str, id: &str) -> bool {
        let now = asset_index::revision(kind, id);
        let key = (kind.to_string(), id.to_string());
        self.cache
            .lock()
            .is_ok_and(|c| c.get(&key).is_some_and(|(at, _)| *at == now))
    }

    /// Read `(kind, id)` into the cache. Only the kinds editors wait for.
    pub fn read(&self, kind: &str, id: &str) {
        if kind == AnimationSequenceAssetKind::KIND {
            self.sequence(id);
        } else if kind == SkeletonAssetKind::KIND {
            self.skeleton(id);
        } else if kind == IkRigAssetKind::KIND {
            self.ik_rig(id);
        }
    }

    fn load<T: Send + Sync + 'static>(
        &self,
        kind: &str,
        id: &str,
        parse: fn(&str) -> Option<T>,
    ) -> Option<Arc<T>> {
        let key = (kind.to_string(), id.to_string());
        let now = asset_index::revision(kind, id);
        let known = self.cache.lock().ok()?.get(&key).cloned();
        if let Some((_, hit)) = known.filter(|(at, _)| *at == now) {
            return hit.and_then(|a| a.downcast::<T>().ok());
        }
        let loaded = (|| {
            let path = ProjectRefIndex::new(&self.root).locate_path(kind, id)?;
            let text = String::from_utf8(engine_fs::virtual_fs::read_file(&path).ok()?).ok()?;
            parse(&text).map(|v| Arc::new(v) as Arc<dyn Any + Send + Sync>)
        })();
        self.cache.lock().ok()?.insert(key, (now, loaded.clone()));
        loaded.and_then(|a| a.downcast::<T>().ok())
    }
}

impl AssetSource for ProjectAssets {
    fn skeleton(&self, id: &str) -> Option<Arc<SkeletonAsset>> {
        self.load(SkeletonAssetKind::KIND, id, |t| {
            SkeletonAsset::parse(t).ok()
        })
    }
    fn sequence(&self, id: &str) -> Option<Arc<AnimSeqAsset>> {
        self.load(AnimationSequenceAssetKind::KIND, id, |t| {
            AnimSeqAsset::parse(t).ok()
        })
    }
    fn blend_space(&self, id: &str) -> Option<Arc<BlendSpaceAsset>> {
        self.load(BlendSpaceAssetKind::KIND, id, |t| {
            BlendSpaceAsset::parse(t).ok()
        })
    }
    fn montage(&self, id: &str) -> Option<Arc<AnimationMontageAsset>> {
        self.load(AnimationMontageAssetKind::KIND, id, |t| {
            AnimationMontageAsset::parse(t).ok()
        })
    }
    fn graph(&self, id: &str) -> Option<Arc<AnimationGraphAsset>> {
        self.load(AnimationGraphAssetKind::KIND, id, |t| {
            AnimationGraphAsset::parse(t).ok()
        })
    }
    fn ik_rig(&self, id: &str) -> Option<Arc<IkRigAsset>> {
        self.load(IkRigAssetKind::KIND, id, |t| IkRigAsset::parse(t).ok())
    }
    fn retarget_profile(&self, id: &str) -> Option<Arc<RetargetProfileAsset>> {
        self.load(RetargetProfileAssetKind::KIND, id, |t| {
            RetargetProfileAsset::parse(t).ok()
        })
    }
    fn ik_retargeter(&self, id: &str) -> Option<Arc<IkRetargetAsset>> {
        self.load(IkRetargeterAssetKind::KIND, id, |t| {
            IkRetargetAsset::parse(t).ok()
        })
    }
    fn pose_db(&self, id: &str) -> Option<Arc<PoseDbAsset>> {
        self.load(PoseDatabaseAssetKind::KIND, id, |t| {
            PoseDbAsset::parse(t).ok()
        })
    }
    fn cached_pose_index(&self, database: &str, key: &str) -> Option<Vec<u8>> {
        pose_db::load_index(&self.root, database, key)
    }
    fn store_pose_index(&self, database: &str, key: &str, payload: &[u8]) {
        if let Err(error) = pose_db::store_index(&self.root, database, key, payload) {
            tracing::warn!(%error, database, "could not store the derived pose index");
        }
    }
}

pub struct GraphPreview {
    instance: AnimInstance,
    pub time: f32,
}

impl GraphPreview {
    /// Take an edited graph and go on from where the preview is.
    pub fn update(
        &mut self,
        asset: &AnimationGraphAsset,
        source: &dyn AssetSource,
    ) -> Result<(), Vec<Diagnostic>> {
        let output = compile_graph(asset, source);
        let graph = output.graph.filter(|_| !has_errors(&output.diagnostics));
        let Some(graph) = graph else {
            return Err(output.diagnostics);
        };
        self.instance
            .set_graph(graph)
            .map_err(|e| vec![Diagnostic::error("preview.instance", e)])
    }

    /// Compile `asset` against `source` and make a transient instance of it.
    pub fn build(
        asset: &AnimationGraphAsset,
        source: &dyn AssetSource,
    ) -> Result<Self, Vec<Diagnostic>> {
        let skeleton_id = asset
            .skeleton
            .as_ref()
            .map(|s| s.as_str().to_string())
            .ok_or_else(|| {
                vec![Diagnostic::error(
                    "preview.no_skeleton",
                    t!("SkeletalEditor.GraphPreview.TheGraphHasNoSkeleton").to_string(),
                )
                .repair(t!("SkeletalEditor.GraphPreview.PickTheGraphSSkeleton").to_string())]
            })?;
        source.skeleton(&skeleton_id).ok_or_else(|| {
            vec![Diagnostic::error(
                "preview.skeleton_unavailable",
                t!("SkeletalEditor.GraphPreview.TheGraphSSkeletonCouldNot").to_string(),
            )]
        })?;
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
        Ok(Self {
            instance,
            time: 0.0,
        })
    }

    pub fn set_parameter(&mut self, name: &str, value: Value) -> Result<(), String> {
        let ty = self
            .instance
            .parameters()
            .find(|p| p.0 == name)
            .map(|p| p.1)
            .ok_or_else(|| {
                t!(
                    "SkeletalEditor.GraphPreview.NoParameterNamedName",
                    name = name
                )
                .to_string()
            })?;
        let bad = || format!("{name} is a {ty:?}");
        let runtime = match ty {
            ParamType::Float => RuntimeValue::Float(value.as_f64().ok_or_else(bad)? as f32),
            ParamType::Int => RuntimeValue::Int(value.as_i64().ok_or_else(bad)? as i32),
            ParamType::Bool => RuntimeValue::Bool(value.as_bool().ok_or_else(bad)?),
            ParamType::Vector => {
                let a = value.as_array().filter(|a| a.len() == 3).ok_or_else(bad)?;
                let n = |i: usize| a[i].as_f64().map(|v| v as f32).ok_or_else(bad);
                RuntimeValue::vector([n(0)?, n(1)?, n(2)?])
            }
        };
        self.instance
            .set_parameter(name, runtime)
            .map_err(|e| format!("{e:?}"))
    }

    /// The preview's parameters with their current values.
    #[cfg(test)]
    pub fn parameters(&self) -> Vec<(String, ParamType, Value)> {
        self.instance
            .parameters()
            .map(|(n, t, v)| {
                let json = match v {
                    RuntimeValue::Float(f) => Value::from(*f),
                    RuntimeValue::Int(i) => Value::from(*i),
                    RuntimeValue::Bool(b) => Value::from(*b),
                    RuntimeValue::Vector(v) => Value::from(vec![v.x, v.y, v.z]),
                    RuntimeValue::Transform(_) => Value::Null,
                };
                (n.to_string(), t, json)
            })
            .collect()
    }

    /// Run the instance forward. `scrub` seeks without producing gameplay events.
    pub fn advance(&mut self, dt: f32, scrub: bool) {
        self.instance.advance(
            dt,
            TimeStep::Variable,
            if scrub {
                UpdateMode::Scrub
            } else {
                UpdateMode::Play
            },
        );
        self.time += dt;
    }

    pub fn pose(&self) -> &Pose {
        self.instance.pose()
    }

    /// What the state machines are doing now.
    pub fn live(&self) -> Live {
        self.instance.live()
    }
}

#[cfg(test)]
mod tests {
    use super::super::anim_graph_model::AnimGraphModel;
    use super::super::ik_rig_model::tests::skeleton;
    use super::super::store::MemStore;
    use super::*;
    use serde_json::json;
    use skeletal_assets::animation::AnimationClip;

    struct Mem {
        skeleton: Arc<SkeletonAsset>,
        sequence: Arc<AnimSeqAsset>,
    }

    impl AssetSource for Mem {
        fn skeleton(&self, id: &str) -> Option<Arc<SkeletonAsset>> {
            (self.skeleton.id.as_str() == id).then(|| self.skeleton.clone())
        }
        fn sequence(&self, id: &str) -> Option<Arc<AnimSeqAsset>> {
            (self.sequence.id.as_str() == id).then(|| self.sequence.clone())
        }
        fn blend_space(&self, _: &str) -> Option<Arc<BlendSpaceAsset>> {
            None
        }
        fn montage(&self, _: &str) -> Option<Arc<AnimationMontageAsset>> {
            None
        }
        fn graph(&self, _: &str) -> Option<Arc<AnimationGraphAsset>> {
            None
        }
        fn ik_rig(&self, _: &str) -> Option<Arc<IkRigAsset>> {
            None
        }
        fn retarget_profile(&self, _: &str) -> Option<Arc<RetargetProfileAsset>> {
            None
        }
        fn ik_retargeter(&self, _: &str) -> Option<Arc<IkRetargetAsset>> {
            None
        }
        fn pose_db(&self, _: &str) -> Option<Arc<PoseDbAsset>> {
            None
        }
    }

    fn fixture() -> (Mem, AnimationGraphAsset) {
        let sk = Arc::new(SkeletonAsset::new(skeleton()));
        let seq = Arc::new(AnimSeqAsset::new(
            Some(sk.id.clone()),
            AnimationClip::bind_pose(),
        ));
        let store = MemStore::default();
        let mut model = AnimGraphModel::open(
            Arc::new(store),
            Path::new("g.animgraph"),
            &AnimationGraphAsset::default().to_text().unwrap(),
        )
        .unwrap();
        model
            .doc
            .apply("skeleton", |a| a.skeleton = Some(sk.id.to_ref()));
        let player = model.add_node("anim.sequence_player", (0.0, 0.0)).unwrap();
        model
            .set_property(&player, "sequence", json!(seq.id.as_str()))
            .unwrap();
        let out = model
            .graph()
            .nodes
            .values()
            .find(|n| n.node_type == "anim.output_pose")
            .unwrap()
            .id
            .clone();
        model.connect((&player, "pose"), (&out, "pose")).unwrap();
        (
            Mem {
                skeleton: sk,
                sequence: seq,
            },
            model.asset().clone(),
        )
    }

    #[test]
    fn a_valid_graph_compiles_runs_and_reports_through_the_real_runtime() {
        let (source, asset) = fixture();
        let mut preview = GraphPreview::build(&asset, &source).expect("compiles");
        preview.advance(0.1, false);
        preview.advance(0.1, true);
        assert!((preview.time - 0.2).abs() < 1e-5);
        assert_eq!(
            preview.pose().bones.len(),
            source.skeleton.skeleton().bones.len()
        );
    }

    #[test]
    fn a_graph_that_does_not_compile_returns_its_diagnostics_instead_of_a_preview() {
        let (source, mut asset) = fixture();
        asset.skeleton = None;
        let err = GraphPreview::build(&asset, &source)
            .err()
            .expect("no skeleton, no preview");
        assert_eq!(err[0].code, "preview.no_skeleton");
        let (source, mut asset) = fixture();
        let out = asset
            .main
            .nodes
            .values()
            .find(|n| n.node_type == "anim.output_pose")
            .unwrap()
            .id
            .clone();
        asset.main.connections.clear();
        for n in asset.main.nodes.values_mut() {
            for p in n.inputs.iter_mut().chain(n.outputs.iter_mut()) {
                p.pin.connected_to.clear();
            }
        }
        let _ = out;
        assert!(
            GraphPreview::build(&asset, &source).is_err(),
            "an Output Pose with nothing wired does not compile"
        );
    }

    #[test]
    fn parameters_are_set_on_the_instance_and_validated() {
        let (source, mut asset) = fixture();
        asset
            .parameters
            .push(skeletal_assets::anim_graph::GraphParameter::new(
                "Speed",
                ParamType::Float,
            ));
        let mut preview = GraphPreview::build(&asset, &source).expect("compiles");
        assert!(preview.set_parameter("Speed", json!(3.0)).is_ok());
        assert!(preview.set_parameter("Speed", json!("fast")).is_err());
        assert!(preview.set_parameter("Ghost", json!(1.0)).is_err());
        assert_eq!(
            preview
                .parameters()
                .iter()
                .find(|p| p.0 == "Speed")
                .map(|p| p.2.clone()),
            Some(json!(3.0))
        );
    }
}
