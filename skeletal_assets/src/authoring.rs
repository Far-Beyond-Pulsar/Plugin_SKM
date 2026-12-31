//! Animation assets written as text: by an assistant, a script or a person
//! without the editor.
//!
//! [`describe`] says how a file of one kind is laid out. [`read`] reads a text
//! as such a file and refuses one with fields that this build would lose.
//! [`pointers`] says where in the file a finding of
//! [`asset_report`](crate::report::asset_report) is. Animation graphs have
//! their own reader and description, [`crate::anim_graph::authoring`]: most of
//! what is in one can be left out.

mod layout;

use std::collections::HashMap;

use pulsar_reflection::{
    AnimationGraphAssetKind, AnimationMontageAssetKind, AnimationSequenceAssetKind, AssetKind,
    BlendSpaceAssetKind, IkRetargeterAssetKind, IkRigAssetKind, RetargetProfileAssetKind,
    SkeletonAssetKind,
};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};

use crate::anim_graph::{authoring as graph, AnimationGraphAsset};
use crate::assets::{AnimSeqAsset, SkeletonAsset};
use crate::blend_space::{BlendSpaceAsset, BLEND_SPACE_VERSION};
use crate::codec::{lost_fields, peek_uuid, pointer_step};
use crate::diagnostics::Diagnostic;
use crate::ik_retarget::IkRetargetAsset;
use crate::ik_rig::IkRigAsset;
use crate::issue::Severity;
use crate::montage::{AnimationMontageAsset, MONTAGE_VERSION};
use crate::retarget::RetargetProfileAsset;

pub use layout::describe;

/// A text read as an asset.
pub struct Authored {
    pub id: String,
    /// The whole file, as it is saved.
    pub text: String,
    /// What was changed in it, and what no check of the asset looks at.
    pub notes: Vec<Diagnostic>,
}

/// Read `text` as an asset of `kind`. `Err` says why it is none, and where; what
/// is wrong inside one is for [`asset_report`](crate::report::asset_report).
pub fn read(kind: &str, text: &str) -> Result<Authored, String> {
    match kind {
        k if k == AnimationGraphAssetKind::KIND => {
            let read = graph::read(text)?;
            Ok(Authored {
                id: read.asset.id.as_str().to_string(),
                text: read.text,
                notes: read.notes,
            })
        }
        k if k == SkeletonAssetKind::KIND => read_as::<SkeletonAsset>(text),
        k if k == AnimationSequenceAssetKind::KIND => read_as::<AnimSeqAsset>(text),
        k if k == BlendSpaceAssetKind::KIND => read_as::<BlendSpaceAsset>(text),
        k if k == AnimationMontageAssetKind::KIND => read_as::<AnimationMontageAsset>(text),
        k if k == IkRigAssetKind::KIND => read_as::<IkRigAsset>(text),
        k if k == IkRetargeterAssetKind::KIND => read_as::<IkRetargetAsset>(text),
        k if k == RetargetProfileAssetKind::KIND => read_as::<RetargetProfileAsset>(text),
        other => Err(format!("`{other}` cannot be written as text")),
    }
}

/// An asset with a codec of its own.
trait Written: DeserializeOwned + Serialize {
    /// Files of an older version than this have another layout.
    const LAYOUT_SINCE: u32 = 0;
    /// The asset, and what reading an older file changed.
    fn parse(text: &str) -> Result<(Self, Vec<String>), String>;
    fn write(&self) -> Result<String, String>;
    fn remarks(&self) -> Vec<Diagnostic> {
        Vec::new()
    }
}

macro_rules! written {
    ($asset:ty) => {
        impl Written for $asset {
            fn parse(text: &str) -> Result<(Self, Vec<String>), String> {
                let asset = <$asset>::parse(text).map_err(|e| e.to_string())?;
                Ok((asset, Vec::new()))
            }
            fn write(&self) -> Result<String, String> {
                self.to_text().map_err(|e| e.to_string())
            }
        }
    };
    ($asset:ty, layout since $version:expr) => {
        impl Written for $asset {
            const LAYOUT_SINCE: u32 = $version;
            fn parse(text: &str) -> Result<(Self, Vec<String>), String> {
                let (asset, migration) =
                    <$asset>::parse_migrating(text).map_err(|e| e.to_string())?;
                Ok((asset, migration.notes))
            }
            fn write(&self) -> Result<String, String> {
                self.to_text().map_err(|e| e.to_string())
            }
        }
    };
}

written!(BlendSpaceAsset, layout since BLEND_SPACE_VERSION);
written!(AnimationMontageAsset, layout since MONTAGE_VERSION);
written!(IkRigAsset);
written!(IkRetargetAsset);
written!(RetargetProfileAsset);

impl Written for SkeletonAsset {
    fn parse(text: &str) -> Result<(Self, Vec<String>), String> {
        Ok((Self::parse(text)?, Vec::new()))
    }
    fn write(&self) -> Result<String, String> {
        Ok(self.to_text())
    }
}

impl Written for AnimSeqAsset {
    fn parse(text: &str) -> Result<(Self, Vec<String>), String> {
        Ok((Self::parse(text)?, Vec::new()))
    }
    fn write(&self) -> Result<String, String> {
        serde_json::to_string_pretty(self).map_err(|e| e.to_string())
    }
    /// A clip is read whatever the order of its keys, and plays wrongly.
    fn remarks(&self) -> Vec<Diagnostic> {
        let unsorted = self.clip.tracks.iter().enumerate().filter(|(_, track)| {
            let mut pairs = track.keyframes.windows(2);
            pairs.any(|pair| pair[1].time < pair[0].time)
        });
        let remarks = unsorted.map(|(i, track)| {
            let what = format!("The keys of `{}` are not in order of time", track.bone_id);
            Diagnostic::warning("animseq.keys_out_of_order", what)
                .at(format!("tracks/{i}/keyframes"))
                .repair("Sort them by time")
        });
        remarks.collect()
    }
}

fn read_as<T: Written>(text: &str) -> Result<Authored, String> {
    let given: Value = serde_json::from_str(text).map_err(|e| format!("not JSON: {e}"))?;
    if !given.is_object() {
        return Err("the file is a JSON object".into());
    }
    peek_uuid(text).ok_or(graph::NO_ID)?;
    let version = given.get("version").and_then(Value::as_u64);
    if version.is_none() && given.get("tracks").is_some() && T::LAYOUT_SINCE > 0 {
        // It would be read as the first version, which had no tracks.
        let current = T::LAYOUT_SINCE;
        return Err(format!(
            "`version` is missing; it is {current} in this build"
        ));
    }
    let old = version.unwrap_or(1) < u64::from(T::LAYOUT_SINCE);

    let (asset, migrated) = T::parse(text).map_err(|why| match locate::<T>(&given) {
        Some(at) if !old => format!("{at}: {why}"),
        _ => why,
    })?;
    let text = asset.write()?;
    let kept: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    // An older file cannot be read as a `T` before its migration, so this cannot
    // tell; the asset tools, which try the whole of `read`, can.
    if !old {
        let lost = unknown_fields::<T>(&given, &kept);
        if !lost.is_empty() {
            return Err(format!(
                "this build does not know these fields and would lose them: {}",
                lost.join(", ")
            ));
        }
    }
    let migrated = migrated
        .into_iter()
        .map(|note| Diagnostic::new(Severity::Info, "asset.migrated", note));
    let mut notes: Vec<Diagnostic> = migrated.collect();
    notes.extend(asset.remarks());
    Ok(Authored {
        id: kept["id"].as_str().unwrap_or_default().to_string(),
        text,
        notes,
    })
}

fn shape_error<T: DeserializeOwned>(file: &Value) -> Option<String> {
    let error = serde_json::from_value::<T>(file.clone()).err()?;
    Some(error.to_string())
}

/// The list item that keeps `file` from having the shape of a `T`, as a JSON
/// pointer; an item inside that item when it is that one. `None` when it is no
/// list item.
fn locate<T: DeserializeOwned>(file: &Value) -> Option<String> {
    shape_error::<T>(file)?;
    // What is left of the file is made smaller around the error: `inside` is
    // where it is in that, `found` where it is in the whole.
    let mut file = file.clone();
    let (mut inside, mut found) = (String::new(), None::<String>);
    loop {
        let lists = take_lists(file.pointer_mut(&inside)?, &inside);
        if shape_error::<T>(&file).is_some() {
            // It is beside the lists.
            return found;
        }
        let fails = |at: &str, items: &[Value]| {
            let mut part = file.clone();
            if let Some(list) = part.pointer_mut(at) {
                *list = Value::Array(items.to_vec());
            }
            shape_error::<T>(&part).is_some()
        };
        let bad = lists.into_iter().find(|(at, items)| fails(at, items));
        let Some((at, mut items)) = bad else {
            return found;
        };
        let (mut good, mut bad) = (0, items.len());
        while bad - good > 1 {
            let middle = usize::midpoint(good, bad);
            if fails(&at, &items[..middle]) {
                bad = middle;
            } else {
                good = middle;
            }
        }
        let index = bad - 1;
        let list = file.pointer_mut(&at)?;
        *list = Value::Array(vec![items.swap_remove(index)]);
        let up = found.unwrap_or_default();
        found = Some(format!("{up}{}/{index}", &at[inside.len()..]));
        inside = format!("{at}/0");
    }
}

/// Empty the lists of objects in `value` that are not in another list. Returns
/// where they were and what they held.
fn take_lists(value: &mut Value, at: &str) -> Vec<(String, Vec<Value>)> {
    let Value::Object(fields) = value else {
        return Vec::new();
    };
    let mut lists = Vec::new();
    for (name, field) in fields {
        let at = format!("{at}/{}", pointer_step(name));
        match field {
            // A list of numbers is a value, such as a vector.
            Value::Array(items) if items.iter().any(Value::is_object) => {
                lists.push((at, std::mem::take(items)));
            }
            _ => lists.extend(take_lists(field, &at)),
        }
    }
    lists
}

/// The fields of `given` that are not in `kept` and that nothing reads. One that
/// holds its default is often not written, so a field that is only missing is not
/// lost: this tries whether a `T` can be read with nonsense in its place.
fn unknown_fields<T: DeserializeOwned>(given: &Value, kept: &Value) -> Vec<String> {
    let mut tried: HashMap<(String, String), bool> = HashMap::new();
    let mut unknown = Vec::new();
    let mut open = lost_fields(given, kept, &[]);
    open.reverse();
    while let Some(at) = open.pop() {
        let known = *tried
            .entry(alike(given, &at))
            .or_insert_with(|| is_read::<T>(given, &at));
        if !known {
            unknown.push(at);
            continue;
        }
        // A part that is read can hold a field that is not.
        let inside: Vec<String> = match given.pointer(&at) {
            Some(Value::Object(fields)) => fields.keys().map(|name| pointer_step(name)).collect(),
            Some(Value::Array(items)) => (0..items.len())
                .filter(|&i| items[i].is_object())
                .map(|i| i.to_string())
                .collect(),
            _ => continue,
        };
        open.extend(inside.into_iter().rev().map(|step| format!("{at}/{step}")));
    }
    unknown
}

/// Fields with the same key are read by the same code: their place whatever the
/// list items on the way, and the variant of what holds them.
fn alike(file: &Value, at: &str) -> (String, String) {
    let steps = at.split('/').map(|step| match step.parse::<usize>() {
        Ok(_) => "*",
        Err(_) => step,
    });
    let place = steps.collect::<Vec<_>>().join("/");
    let holder = at.rsplit_once('/').and_then(|(up, _)| file.pointer(up));
    let variant = ["type", "kind", "mode"].map(|tag| {
        let variant = holder.and_then(|holder| holder.get(tag)?.as_str());
        variant.unwrap_or_default()
    });
    (place, variant.join("/"))
}

/// Whether a `T` looks at the field: no type takes both a text and an object it
/// has never heard of.
fn is_read<T: DeserializeOwned>(file: &Value, at: &str) -> bool {
    let nonsense = [json!("\u{1}"), json!({ "\u{1}": [null] })];
    nonsense.into_iter().any(|nonsense| {
        let mut trial = file.clone();
        if let Some(field) = trial.pointer_mut(at) {
            *field = nonsense;
        }
        serde_json::from_value::<T>(trial).is_err()
    })
}

/// Says where in `file`, an asset of `kind`, the location of a finding about it
/// is, as a JSON pointer. A location outside it stays as it is.
pub fn pointers(kind: &str, file: &str) -> Box<dyn Fn(&str) -> String> {
    if kind == AnimationGraphAssetKind::KIND {
        return match AnimationGraphAsset::parse(file) {
            Ok(asset) => Box::new(move |location| graph::pointer(&asset, location)),
            Err(_) => Box::new(str::to_string),
        };
    }
    let kind = kind.to_string();
    let file: Value = serde_json::from_str(file).unwrap_or_default();
    Box::new(move |location| {
        place_of(&kind, &file, location).unwrap_or_else(|| location.to_string())
    })
}

fn place_of(kind: &str, file: &Value, location: &str) -> Option<String> {
    let named = |name: &str, wanted: &str| {
        find(file, "", &|value| {
            value.get(name).and_then(Value::as_str) == Some(wanted)
        })
    };
    let Some((of, rest)) = location.split_once(':') else {
        let mut names = ["id", "bone_id", "bone"].into_iter();
        return walk(file, location).or_else(|| names.find_map(|name| named(name, location)));
    };
    // `<kind>:<id>/<field>`, as the dependency edges name it.
    let (id, via) = rest.split_once('/').unwrap_or((rest, ""));
    if of == kind && file.get("id").and_then(Value::as_str) == Some(id) {
        return walk(file, via);
    }
    // Another asset: where this one names it.
    find(file, "", &|value| value.as_str() == Some(id))
}

/// `via` as a JSON pointer: names of fields, and ids or places of list items.
fn walk(file: &Value, via: &str) -> Option<String> {
    let (mut value, mut at) = (file, String::new());
    for step in via.split('/').filter(|step| !step.is_empty()) {
        let step = match value {
            Value::Array(items) => {
                let named = |item: &Value| item.get("id").and_then(Value::as_str) == Some(step);
                let index = items.iter().position(named);
                index.or_else(|| step.parse().ok())?.to_string()
            }
            _ => pointer_step(step),
        };
        value = value.pointer(&format!("/{step}"))?;
        at = format!("{at}/{step}");
    }
    Some(at)
}

/// The first value inside `value` that `is_it`.
fn find(value: &Value, at: &str, is_it: &dyn Fn(&Value) -> bool) -> Option<String> {
    let look = |step: &str, value: &Value| {
        let at = format!("{at}/{}", pointer_step(step));
        if is_it(value) {
            Some(at)
        } else {
            find(value, &at, is_it)
        }
    };
    match value {
        Value::Object(fields) => fields.iter().find_map(|(name, value)| look(name, value)),
        Value::Array(items) => {
            let mut items = items.iter().enumerate();
            items.find_map(|(i, value)| look(&i.to_string(), value))
        }
        _ => None,
    }
}
