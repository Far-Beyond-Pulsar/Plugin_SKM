//! The skeletons animators play on, one of each: every character of one
//! skeleton reads the same bones, so a crowd's are in the caches already and
//! are not made again for each of them.

use std::sync::{Arc, Mutex, PoisonError, Weak};

use skeletal_assets::assets::SkeletonAsset;
use skeletal_assets::runtime::pose::RuntimeSkeleton;

/// A skeleton as an animator plays on it, and the ids of its bones.
pub(super) type Rig = (Arc<RuntimeSkeleton>, Arc<[String]>);

struct Known {
    asset: Weak<SkeletonAsset>,
    skeleton: Weak<RuntimeSkeleton>,
    bones: Arc<[String]>,
}

/// Those somebody plays on.
static KNOWN: Mutex<Vec<Known>> = Mutex::new(Vec::new());

/// What to play on for `asset`. With none, or one that cannot be used, it is
/// empty: an animation still runs its clock (and notifies) before a mesh has
/// loaded.
pub(super) fn of(asset: Option<&Arc<SkeletonAsset>>) -> Rig {
    let Some(asset) = asset else {
        return empty();
    };
    let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
    let same = |known: &&Known| std::ptr::eq(known.asset.as_ptr(), Arc::as_ptr(asset));
    if let Some(found) = known.iter().find(same)
        && let Some(skeleton) = found.skeleton.upgrade()
    {
        return (skeleton, found.bones.clone());
    }
    let skeleton = match RuntimeSkeleton::new(asset.id.as_str(), &asset.skeleton()) {
        Ok(skeleton) => Arc::new(skeleton),
        Err(error) => {
            tracing::warn!(%error, "the skeleton cannot be used for animation");
            return empty();
        }
    };
    let bones: Arc<[String]> = skeleton.ids.iter().cloned().collect();
    known.retain(|known| known.skeleton.strong_count() > 0);
    known.push(Known {
        asset: Arc::downgrade(asset),
        skeleton: Arc::downgrade(&skeleton),
        bones: bones.clone(),
    });
    (skeleton, bones)
}

fn empty() -> Rig {
    let none = skeletal_assets::skeleton::Skeleton::default();
    let skeleton = RuntimeSkeleton::new("", &none).expect("no bones are a skeleton");
    (Arc::new(skeleton), Arc::default())
}
