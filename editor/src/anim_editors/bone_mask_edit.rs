//! Editing the per-layer bone masks of a Layered Blend per Bone node.
//!
//! The node's `masks` property is an array of [`BoneMaskSpec`], one per layer.
//! A mask is a default weight plus ordered branches (a bone, how many levels
//! below it, a weight); later branches override earlier ones. Every command
//! here takes and returns the property's JSON, so the model applies it as one
//! undoable property edit, and every result is validated against the graph's
//! skeleton so a mask that names a bone the skeleton does not have is refused
//! at the edit rather than at compile time.

use rust_i18n::t;
use serde_json::Value;
use skeletal_assets::bone_mask::{BoneMaskSpec, MaskBranch, NamedBoneMask};
use skeletal_assets::skeleton::Skeleton;

/// The masks of a node with `layers` layers; missing layers are empty masks
/// (weight 0 everywhere), which is also what the runtime does for them.
pub fn read(value: &Value, layers: usize) -> Vec<BoneMaskSpec> {
    let mut specs: Vec<BoneMaskSpec> = value
        .as_array()
        .map(|a| {
            a.iter()
                .map(|m| serde_json::from_value(m.clone()).unwrap_or_default())
                .collect()
        })
        .unwrap_or_default();
    let layers = layers.max(1);
    specs.resize_with(layers, BoneMaskSpec::default);
    specs.truncate(layers);
    specs
}

pub fn write(specs: &[BoneMaskSpec]) -> Value {
    serde_json::to_value(specs).unwrap_or(Value::Null)
}

/// Whether `value` is a well-formed `masks` property for `skeleton`.
pub fn validate(
    value: &Value,
    skeleton: Option<&Skeleton>,
    library: &[NamedBoneMask],
) -> Result<(), String> {
    if value.is_null() || value == &Value::String(String::new()) {
        return Ok(());
    }
    let array = value
        .as_array()
        .ok_or(t!("SkeletalEditor.BoneMaskEdit.MasksMustBeAListWith").to_string())?;
    for (layer, spec) in array.iter().enumerate() {
        let spec: BoneMaskSpec = serde_json::from_value(spec.clone()).map_err(|e| {
            t!(
                "SkeletalEditor.BoneMaskEdit.LayerLayerE",
                layer = layer,
                e = e
            )
            .to_string()
        })?;
        spec.validate().map_err(|e| {
            t!(
                "SkeletalEditor.BoneMaskEdit.LayerLayerE",
                layer = layer,
                e = e
            )
            .to_string()
        })?;
        if let Some(skeleton) = skeleton {
            let missing = spec.missing_bones_in(skeleton, library).map_err(|e| {
                t!(
                    "SkeletalEditor.BoneMaskEdit.LayerLayerE",
                    layer = layer,
                    e = e
                )
                .to_string()
            })?;
            if let Some(missing) = missing.first() {
                return Err(t!(
                    "SkeletalEditor.BoneMaskEdit.LayerLayerNamesBoneMissingWhich",
                    layer = layer,
                    missing = missing
                )
                .to_string());
            }
        }
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq)]
pub enum Preset {
    /// `bone` and everything below it takes the layer (an upper body from the spine).
    Subtree(String),
    /// Everything except `bone` and what is below it (a lower body).
    #[cfg(test)]
    Except(String),
}

pub fn apply_preset(spec: &mut BoneMaskSpec, preset: &Preset) {
    *spec = match preset {
        Preset::Subtree(bone) => BoneMaskSpec {
            branches: vec![MaskBranch {
                bone: bone.clone(),
                depth: None,
                weight: 1.0,
            }],
            default_weight: 0.0,
            ..Default::default()
        },
        #[cfg(test)]
        Preset::Except(bone) => BoneMaskSpec {
            branches: vec![MaskBranch {
                bone: bone.clone(),
                depth: None,
                weight: 0.0,
            }],
            default_weight: 1.0,
            ..Default::default()
        },
    };
}

/// Make `spec` follow the skeleton mask `name`.
pub fn use_named(spec: &mut BoneMaskSpec, name: &str) {
    *spec = BoneMaskSpec::named(name);
}

/// Copy the rule of the skeleton mask `spec` names into `spec`, so it is authored here from now on.
pub fn detach(spec: &mut BoneMaskSpec, library: &[NamedBoneMask]) -> Result<(), String> {
    let rule = spec.resolve(library)?.clone();
    *spec = rule;
    Ok(())
}

pub fn add_branch(spec: &mut BoneMaskSpec, bone: &str) {
    spec.branches.push(MaskBranch {
        bone: bone.to_string(),
        depth: None,
        weight: 1.0,
    });
}

pub fn remove_branch(spec: &mut BoneMaskSpec, index: usize) -> bool {
    if index < spec.branches.len() {
        spec.branches.remove(index);
        true
    } else {
        false
    }
}

/// What a branch field edits.
#[derive(Clone, Debug, PartialEq)]
pub enum BranchField {
    /// `None` is the whole subtree.
    Depth(Option<u32>),
    Weight(f32),
}

pub fn set_branch(spec: &mut BoneMaskSpec, index: usize, field: BranchField) -> Result<(), String> {
    let branch = spec
        .branches
        .get_mut(index)
        .ok_or(t!("SkeletalEditor.BoneMaskEdit.NoSuchBranch").to_string())?;
    match field {
        BranchField::Depth(depth) => branch.depth = depth,
        BranchField::Weight(w) => {
            if !w.is_finite() || !(0.0..=1.0).contains(&w) {
                return Err(t!("SkeletalEditor.BoneMaskEdit.AWeightIsBetween0And").to_string());
            }
            branch.weight = w;
        }
    }
    Ok(())
}

pub fn set_default_weight(spec: &mut BoneMaskSpec, weight: f32) -> Result<(), String> {
    if !weight.is_finite() || !(0.0..=1.0).contains(&weight) {
        return Err(t!("SkeletalEditor.BoneMaskEdit.AWeightIsBetween0And").to_string());
    }
    spec.default_weight = weight;
    Ok(())
}

/// How many bones have any weight, and how many there are, for the summary line.
pub fn coverage(
    spec: &BoneMaskSpec,
    skeleton: &Skeleton,
    library: &[NamedBoneMask],
) -> (usize, usize) {
    let weights = spec
        .weights_in(skeleton, library)
        .unwrap_or_else(|_| vec![0.0; skeleton.bones.len()]);
    (weights.iter().filter(|w| **w > 0.0).count(), weights.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::sample;
    use serde_json::json;

    #[test]
    fn presets_branches_and_weights_edit_the_spec_and_validate_against_the_skeleton() {
        let skeleton = sample::humanoid_skeleton();
        let spine = skeleton
            .bones
            .iter()
            .find(|b| b.name.to_lowercase().contains("spine"))
            .expect("a spine")
            .id
            .clone();
        let mut spec = BoneMaskSpec::default();
        apply_preset(&mut spec, &Preset::Subtree(spine.clone()));
        let (covered, total) = coverage(&spec, &skeleton, &[]);
        assert!(
            covered > 1 && covered < total,
            "an upper body covers some of the bones: {covered}/{total}"
        );
        apply_preset(&mut spec, &Preset::Except(spine.clone()));
        let (lower, _) = coverage(&spec, &skeleton, &[]);
        assert_eq!(
            lower + covered,
            total,
            "the two presets partition the skeleton"
        );

        add_branch(&mut spec, &spine);
        add_branch(&mut spec, &skeleton.bones[0].id);
        assert!(set_branch(&mut spec, 1, BranchField::Weight(2.0)).is_err());
        set_branch(&mut spec, 1, BranchField::Weight(0.25)).unwrap();
        set_branch(&mut spec, 1, BranchField::Depth(Some(1))).unwrap();
        assert!(set_default_weight(&mut spec, f32::NAN).is_err());
        assert!(remove_branch(&mut spec, 2) && !remove_branch(&mut spec, 9));

        let value = write(&[spec.clone()]);
        assert_eq!(
            read(&value, 1),
            vec![spec.clone()],
            "the property round-trips"
        );
        assert!(validate(&value, Some(&skeleton), &[]).is_ok());
        let bad =
            json!([{ "branches": [{ "bone": "ghost", "weight": 1.0 }], "default_weight": 0.0 }]);
        assert!(validate(&bad, Some(&skeleton), &[])
            .unwrap_err()
            .contains("ghost"));
        assert!(
            validate(&bad, None, &[]).is_ok(),
            "without a skeleton only the local rules apply"
        );
        assert!(validate(
            &json!([{ "branches": [], "default_weight": 3.0 }]),
            None,
            &[]
        )
        .is_err());
        assert!(validate(&json!("nope"), None, &[]).is_err());
    }

    #[test]
    fn a_layer_can_follow_a_skeleton_mask_and_detach_back_to_an_inline_copy() {
        let skeleton = sample::humanoid_skeleton();
        let rule = BoneMaskSpec {
            branches: vec![MaskBranch {
                bone: skeleton.bones[1].id.clone(),
                depth: None,
                weight: 1.0,
            }],
            ..Default::default()
        };
        let library = vec![NamedBoneMask {
            name: "Upper".into(),
            spec: rule.clone(),
        }];
        let mut spec = BoneMaskSpec::default();
        use_named(&mut spec, "Upper");
        assert_eq!(
            coverage(&spec, &skeleton, &library),
            coverage(&rule, &skeleton, &[])
        );
        assert!(validate(&write(&[spec.clone()]), Some(&skeleton), &library).is_ok());
        assert!(
            validate(&write(&[spec.clone()]), Some(&skeleton), &[]).is_err(),
            "a name the skeleton lacks is refused"
        );
        detach(&mut spec, &library).unwrap();
        assert_eq!(spec, rule);
        assert!(detach(&mut BoneMaskSpec::named("Nope"), &library).is_err());
    }

    #[test]
    fn layers_are_padded_and_truncated_to_the_node_count() {
        assert_eq!(read(&Value::Null, 3).len(), 3);
        let two = write(&[
            BoneMaskSpec::default(),
            BoneMaskSpec {
                branches: vec![],
                default_weight: 0.5,
                ..Default::default()
            },
        ]);
        assert_eq!(read(&two, 1).len(), 1);
        assert_eq!(read(&two, 3)[1].default_weight, 0.5);
    }
}
