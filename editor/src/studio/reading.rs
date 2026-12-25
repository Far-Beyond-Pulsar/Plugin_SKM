//! Assets an editor waits for: read in an editor task, then used from the
//! editor's own cache.

use editor_task_queue::{TaskDescription, TaskDuration};
use gpui::{Context, Task};
use rust_i18n::t;
use ui_common::in_task::InTask as _;

use crate::anim_editors::graph_preview::ProjectAssets;

/// Read what `wanted` names (kind, id) off the UI thread into the cache `files`
/// gives, then run `then`. When all of it is read already, `then` runs at once
/// and there is no task. Keep the task: dropping it (the tab closed, or a newer
/// request) skips `then`.
pub fn with_read<E: 'static>(
    files: fn(&E) -> Option<&ProjectAssets>,
    this: &mut E,
    wanted: Vec<(&'static str, String)>,
    cx: &mut Context<E>,
    then: impl FnOnce(&mut E, &mut Context<E>) + 'static,
) -> Option<Task<()>> {
    let pending = files(this).map(|files| (unread(files, wanted), files.fork()));
    let Some((wanted, reader)) = pending.filter(|(wanted, _)| !wanted.is_empty()) else {
        then(this, cx);
        return None;
    };
    Some(cx.in_task(
        TaskDescription::new(
            t!("SkeletalEditor.Reading.ReadAnimationAssets").to_string(),
            "animation",
            TaskDuration::Short,
        ),
        move |ctx| {
            ctx.set_phase(t!("SkeletalEditor.Reading.Reading").to_string());
            for (kind, id) in &wanted {
                reader.read(kind, id);
            }
            reader
        },
        move |this, reader, cx| {
            if let Some(files) = files(this) {
                files.adopt(reader);
            }
            then(this, cx);
            cx.notify();
        },
    ))
}

/// Those of `wanted` that asking `files` for would read from disk.
pub fn unread(
    files: &ProjectAssets,
    mut wanted: Vec<(&'static str, String)>,
) -> Vec<(&'static str, String)> {
    wanted.retain(|(kind, id)| !files.is_read(kind, id));
    wanted
}

#[cfg(test)]
mod tests {
    use pulsar_reflection::{AnimationSequenceAssetKind, AssetKind};

    use super::*;

    #[test]
    fn what_was_read_elsewhere_is_not_read_again() {
        let dir = tempfile::tempdir().unwrap();
        let files = ProjectAssets::new(dir.path());
        let wanted = vec![(AnimationSequenceAssetKind::KIND, "walk".to_string())];
        assert_eq!(unread(&files, wanted.clone()), wanted);
        let reader = files.fork();
        reader.read(AnimationSequenceAssetKind::KIND, "walk");
        files.adopt(reader);
        assert!(unread(&files, wanted).is_empty());
    }
}
