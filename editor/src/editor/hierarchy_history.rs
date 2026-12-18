//! sparse bone changes use the host's bounded per-document history.

use crate::core::skeleton::Bone;
use crate::core::Skeleton;
use plugin_editor_api::UndoEntry;
use skeletal_assets::sockets::{Socket, Sockets};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Selection {
    pub bone: Option<String>,
    pub socket: Option<String>,
}

type SocketEntries = Vec<(usize, Socket)>;

pub(crate) struct HierarchyEdit {
    label: &'static str,
    before: Vec<(usize, Bone)>,
    after: Vec<(usize, Bone)>,
    sockets: Option<(SocketEntries, SocketEntries)>,
    socket_transform: Option<(Socket, Socket)>,
    selection: (Selection, Selection),
}

impl HierarchyEdit {
    pub fn bone_transform(
        index: usize,
        before: Bone,
        after: Bone,
        selection: Selection,
    ) -> Option<Self> {
        if before == after {
            return None;
        }
        Some(Self {
            label: "Edit transform",
            before: vec![(index, before)],
            after: vec![(index, after)],
            sockets: None,
            socket_transform: None,
            selection: (selection.clone(), selection),
        })
    }

    pub fn socket_transform(before: Socket, after: Socket, selection: Selection) -> Option<Self> {
        (before != after).then(|| Self {
            label: "Edit transform",
            before: Vec::new(),
            after: Vec::new(),
            sockets: None,
            socket_transform: Some((before, after)),
            selection: (selection.clone(), selection),
        })
    }

    pub fn between(
        label: &'static str,
        before: &Skeleton,
        after: &Skeleton,
        old_sockets: Option<Sockets>,
        sockets: &Sockets,
        selection: (Selection, Selection),
    ) -> Option<Self> {
        let changed = |source: &Skeleton, other: &Skeleton| {
            let by_id: std::collections::HashMap<_, _> =
                other.bones.iter().map(|b| (b.id.as_str(), b)).collect();
            source
                .bones
                .iter()
                .enumerate()
                .filter(|(_, b)| by_id.get(b.id.as_str()).copied() != Some(*b))
                .map(|(i, b)| (i, b.clone()))
                .collect::<Vec<_>>()
        };
        let before_bones = changed(before, after);
        let after_bones = changed(after, before);
        let sockets = old_sockets.and_then(|old| {
            let changed = |source: &Sockets, other: &Sockets| {
                let by_id: std::collections::HashMap<_, _> =
                    other.iter().map(|s| (s.id.as_str(), s)).collect();
                source
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| by_id.get(s.id.as_str()).copied() != Some(*s))
                    .map(|(i, s)| (i, s.clone()))
                    .collect::<SocketEntries>()
            };
            let before = changed(&old, sockets);
            let after = changed(sockets, &old);
            (!before.is_empty() || !after.is_empty()).then_some((before, after))
        });
        if before_bones.is_empty() && after_bones.is_empty() && sockets.is_none() {
            return None;
        }
        Some(Self {
            label,
            before: before_bones,
            after: after_bones,
            sockets,
            socket_transform: None,
            selection,
        })
    }

    /// Undo or redo this edit on the hierarchy as it is now. Only what this
    /// edit changed goes back: a field someone else changed since keeps their
    /// value, and a bone they hung something on is not removed.
    pub fn apply(&self, skeleton: &mut Skeleton, sockets: &mut Sockets, redo: bool) -> Selection {
        let (from, to) = if redo {
            (&self.before, &self.after)
        } else {
            (&self.after, &self.before)
        };
        let socket_sides = self.sockets.as_ref().map(|(before, after)| {
            if redo {
                (before, after)
            } else {
                (after, before)
            }
        });
        if from.len() == 1 && to.len() == 1 && from[0].0 == to[0].0 && from[0].1.id == to[0].1.id {
            let at = skeleton
                .bones
                .get(to[0].0)
                .filter(|b| b.id == to[0].1.id)
                .map(|_| to[0].0)
                .or_else(|| skeleton.bones.iter().position(|b| b.id == to[0].1.id));
            if let Some(at) = at {
                let next = merge_bone(&skeleton.bones[at], &from[0].1, &to[0].1);
                let parent = skeleton.bones[at].parent.clone();
                let moved = next.parent != parent;
                skeleton.bones[at] = next;
                // Someone else's reparenting can make mine a cycle.
                if moved && skeleton.validate().is_err() {
                    skeleton.bones[at].parent = parent;
                }
            }
        } else if !from.is_empty() || !to.is_empty() {
            apply_bones(skeleton, sockets, from, to, socket_sides.map(|s| s.0));
        }
        if let Some((from, to)) = socket_sides {
            for (_, socket) in from {
                if !to.iter().any(|(_, s)| s.id == socket.id) {
                    let _ = sockets.remove(&socket.id);
                }
            }
            for (index, socket) in to {
                match from.iter().find(|(_, s)| s.id == socket.id) {
                    Some((_, was)) => set_socket(skeleton, sockets, was, socket),
                    None => {
                        // Its bone or name may have been taken since.
                        let _ = sockets.insert_at(skeleton, *index, socket.clone());
                    }
                }
            }
        }
        if let Some((before, after)) = &self.socket_transform {
            let (from, to) = if redo {
                (before, after)
            } else {
                (after, before)
            };
            set_socket(skeleton, sockets, from, to);
        }
        if redo {
            &self.selection.1
        } else {
            &self.selection.0
        }
        .clone()
    }
}

/// `to`, unless someone else changed the value since it was `from`.
fn keep<T: PartialEq + Clone>(now: &T, from: &T, to: &T) -> T {
    if now == from {
        to.clone()
    } else {
        now.clone()
    }
}

fn merge_bone(now: &Bone, from: &Bone, to: &Bone) -> Bone {
    Bone {
        id: now.id.clone(),
        name: keep(&now.name, &from.name, &to.name),
        parent: keep(&now.parent, &from.parent, &to.parent),
        bind_transform: keep(&now.bind_transform, &from.bind_transform, &to.bind_transform),
    }
}

/// Take a socket back from `from` to `to`; one that is gone stays gone.
fn set_socket(skeleton: &Skeleton, sockets: &mut Sockets, from: &Socket, to: &Socket) {
    let Some(now) = sockets.get(&to.id) else {
        return;
    };
    let next = Socket {
        id: now.id.clone(),
        name: keep(&now.name, &from.name, &to.name),
        bone_id: keep(&now.bone_id, &from.bone_id, &to.bone_id),
        local_transform: keep(
            &now.local_transform,
            &from.local_transform,
            &to.local_transform,
        ),
    };
    // Rejected only when others' changes make it invalid.
    let _ = sockets.set(skeleton, next);
}

/// Replace the bones of `from` with those of `to`, each at its old position.
fn apply_bones(
    skeleton: &mut Skeleton,
    sockets: &Sockets,
    from: &[(usize, Bone)],
    to: &[(usize, Bone)],
    own_sockets: Option<&SocketEntries>,
) {
    let from_ids: HashMap<&str, &Bone> = from.iter().map(|(_, b)| (b.id.as_str(), b)).collect();
    let to_ids: HashSet<&str> = to.iter().map(|(_, b)| b.id.as_str()).collect();
    let now: HashMap<&str, &Bone> = skeleton.bones.iter().map(|b| (b.id.as_str(), b)).collect();

    // What goes back in: changed bones that still exist, and removed ones.
    let mut put: Vec<(usize, Bone)> = to
        .iter()
        .filter_map(|(index, bone)| {
            let id = bone.id.as_str();
            match (now.get(id), from_ids.get(id)) {
                (Some(current), Some(from)) => Some((*index, merge_bone(current, from, bone))),
                (None, None) => Some((*index, bone.clone())),
                _ => None,
            }
        })
        .collect();

    // Bones this edit added go, unless someone else now depends on them.
    let mut drop: HashSet<&str> = from_ids
        .keys()
        .copied()
        .filter(|id| !to_ids.contains(id))
        .collect();
    loop {
        let replaced = |id: &str| put.iter().any(|(_, b)| b.id == id);
        let kept = skeleton
            .bones
            .iter()
            .filter(|b| !drop.contains(b.id.as_str()) && !replaced(&b.id))
            .filter_map(|b| b.parent.as_deref())
            .chain(put.iter().filter_map(|(_, b)| b.parent.as_deref()))
            .chain(
                sockets
                    .iter()
                    .filter(|s| {
                        !own_sockets.is_some_and(|own| own.iter().any(|(_, o)| o.id == s.id))
                    })
                    .map(|s| s.bone_id.as_str()),
            )
            .find_map(|id| drop.get(id).copied());
        match kept {
            Some(id) => drop.remove(id),
            None => break,
        };
    }

    // A removed bone whose parent someone else deleted stays removed.
    loop {
        let present: HashSet<&str> = skeleton
            .bones
            .iter()
            .map(|b| b.id.as_str())
            .filter(|id| !drop.contains(id))
            .chain(put.iter().map(|(_, b)| b.id.as_str()))
            .collect();
        let orphan = put.iter().position(|(_, b)| {
            !now.contains_key(b.id.as_str())
                && b.parent.as_deref().is_some_and(|parent| !present.contains(parent))
        });
        std::mem::drop(present);
        match orphan {
            Some(at) => put.remove(at),
            None => break,
        };
    }

    let out: HashSet<String> = drop
        .iter()
        .map(|id| id.to_string())
        .chain(put.iter().map(|(_, b)| b.id.clone()))
        .collect();
    let original = skeleton.bones.clone();
    let mut remaining = std::mem::take(&mut skeleton.bones)
        .into_iter()
        .filter(|b| !out.contains(&b.id));
    let mut changes = put.into_iter().peekable();
    let mut bones = Vec::with_capacity(original.len() + to.len());
    loop {
        if changes.peek().is_some_and(|(index, _)| *index <= bones.len()) {
            bones.extend(changes.next().map(|(_, b)| b));
            continue;
        }
        match remaining.next() {
            Some(bone) => bones.push(bone),
            None => {
                bones.extend(changes.map(|(_, b)| b));
                break;
            }
        }
    }
    skeleton.bones = bones;
    // Others' reparenting can make the result a cycle: leave it as it was.
    if skeleton.validate().is_err() {
        skeleton.bones = original;
    }
}

impl UndoEntry for HierarchyEdit {
    fn label(&self) -> String {
        self.label.into()
    }
    fn merge(&mut self, next: &Self) -> bool {
        if self.label != "Edit transform"
            || next.label != self.label
            || self.selection.1 != next.selection.0
        {
            return false;
        }
        if self.after != next.before
            || self.sockets.as_ref().map(|s| &s.1) != next.sockets.as_ref().map(|s| &s.0)
            || self.socket_transform.as_ref().map(|s| &s.1)
                != next.socket_transform.as_ref().map(|s| &s.0)
        {
            return false;
        }
        self.after = next.after.clone();
        if let (Some(ours), Some(theirs)) = (&mut self.sockets, &next.sockets) {
            ours.1 = theirs.1.clone();
        }
        if let (Some(ours), Some(theirs)) = (&mut self.socket_transform, &next.socket_transform) {
            ours.1 = theirs.1.clone();
        }
        self.selection.1 = next.selection.1.clone();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::Transform;
    use plugin_editor_api::History;
    #[test]
    fn sparse_history_restores_order_parent_transforms_and_selection() {
        let mut skeleton = Skeleton::default();
        for (id, parent) in [
            ("root", None),
            ("arm", Some("root")),
            ("hand", Some("arm")),
            ("leg", Some("root")),
        ] {
            skeleton
                .add_bone(Bone {
                    id: id.into(),
                    name: id.into(),
                    parent: parent.map(str::to_owned),
                    bind_transform: Transform::IDENTITY,
                })
                .unwrap();
        }
        let original = skeleton.clone();
        let selected = Selection {
            bone: Some("hand".into()),
            socket: None,
        };
        let mut history = History::with_capacity(3);
        let mut sockets = Sockets::default();
        for (label, operation) in [
            ("Rename bone", 0),
            ("Reparent bone", 1),
            ("Delete subtree", 2),
        ] {
            let before = skeleton.clone();
            match operation {
                0 => skeleton.rename_bone("hand", "Palm".into()).unwrap(),
                1 => skeleton.reparent_bone("arm", Some("leg")).unwrap(),
                _ => {
                    skeleton.remove_subtree("arm").unwrap();
                }
            }
            history.push(
                HierarchyEdit::between(
                    label,
                    &before,
                    &skeleton,
                    Some(sockets.clone()),
                    &sockets,
                    (selected.clone(), selected.clone()),
                )
                .unwrap(),
            );
        }
        let final_state = skeleton.clone();
        while history.can_undo() {
            history.undo(|edit| {
                assert_eq!(edit.apply(&mut skeleton, &mut sockets, false), selected);
                skeleton.validate().unwrap();
                true
            });
        }
        assert_eq!(skeleton, original);
        assert!(!history.is_dirty());
        while history.can_redo() {
            history.redo(|edit| {
                edit.apply(&mut skeleton, &mut sockets, true);
                skeleton.validate().unwrap();
                true
            });
        }
        assert_eq!(skeleton, final_state);
    }
}

#[cfg(test)]
mod socket_history_tests {
    use super::*;
    use crate::core::Transform;
    use plugin_editor_api::History;
    use skeletal_assets::sockets::Socket;
    #[test]
    fn socket_history_is_bounded_and_transform_changes_merge() {
        let skeleton = Skeleton {
            bones: vec![Bone {
                id: "root".into(),
                name: "Root".into(),
                parent: None,
                bind_transform: Transform::IDENTITY,
            }],
        };
        let selected = Selection {
            bone: Some("root".into()),
            socket: Some("attachment".into()),
        };
        let mut sockets = Sockets::default();
        sockets
            .add(
                &skeleton,
                Socket {
                    id: "attachment".into(),
                    name: "Weapon".into(),
                    bone_id: "root".into(),
                    local_transform: Transform::IDENTITY,
                },
            )
            .unwrap();
        let mut history = History::with_capacity(2);
        for value in [1.0, 2.0, 3.0] {
            let before = sockets.clone();
            let mut socket = sockets.get("attachment").unwrap().clone();
            socket.local_transform.translation.x = value;
            sockets.set(&skeleton, socket).unwrap();
            history.push(
                HierarchyEdit::between(
                    "Edit transform",
                    &skeleton,
                    &skeleton,
                    Some(before),
                    &sockets,
                    (selected.clone(), selected.clone()),
                )
                .unwrap(),
            );
        }
        assert_eq!(history.len(), 1);
        let mut skeleton = skeleton;
        history.undo(|edit| {
            edit.apply(&mut skeleton, &mut sockets, false);
            true
        });
        assert_eq!(
            sockets.get("attachment").unwrap().local_transform,
            Transform::IDENTITY
        );
        history.redo(|edit| {
            edit.apply(&mut skeleton, &mut sockets, true);
            true
        });
        assert_eq!(
            sockets
                .get("attachment")
                .unwrap()
                .local_transform
                .translation
                .x,
            3.0
        );
        history.mark_saved();
        for value in [4.0, 5.0, 6.0] {
            history.seal();
            let before = sockets.clone();
            let mut socket = sockets.get("attachment").unwrap().clone();
            socket.local_transform.translation.x = value;
            sockets.set(&skeleton, socket).unwrap();
            history.push(
                HierarchyEdit::between(
                    "Edit transform",
                    &skeleton,
                    &skeleton,
                    Some(before),
                    &sockets,
                    (selected.clone(), selected.clone()),
                )
                .unwrap(),
            );
        }
        assert_eq!(history.len(), 2);
        assert!(history.is_dirty());
    }
}

#[cfg(test)]
mod allocation_tests {
    use super::*;
    use crate::core::Transform;
    use plugin_editor_api::History;

    #[test]
    fn transform_history_captures_only_the_target_and_replays_in_place() {
        let mut skeleton = Skeleton {
            bones: (0..1000)
                .map(|i| Bone {
                    id: i.to_string(),
                    name: i.to_string(),
                    parent: None,
                    bind_transform: Transform::IDENTITY,
                })
                .collect(),
        };
        let mut sockets = Sockets::default();
        for i in 0..1000 {
            sockets
                .add(
                    &skeleton,
                    Socket {
                        id: i.to_string(),
                        name: i.to_string(),
                        bone_id: i.to_string(),
                        local_transform: Transform::IDENTITY,
                    },
                )
                .unwrap();
        }
        let selection = Selection {
            bone: Some("0".into()),
            socket: None,
        };
        let before = skeleton.bones[0].clone();
        skeleton.bones[0].bind_transform.translation.x = 3.0;
        let bone_edit =
            HierarchyEdit::bone_transform(0, before, skeleton.bones[0].clone(), selection.clone())
                .unwrap();
        assert_eq!(bone_edit.before.len(), 1);
        assert!(bone_edit.sockets.is_none());
        let bones_ptr = skeleton.bones.as_ptr();
        bone_edit.apply(&mut skeleton, &mut sockets, false);
        assert_eq!(skeleton.bones.as_ptr(), bones_ptr);
        let before = sockets.get("0").unwrap().clone();
        let mut after = before.clone();
        after.local_transform.translation.x = 3.0;
        sockets.set(&skeleton, after.clone()).unwrap();
        let socket_edit = HierarchyEdit::socket_transform(
            before,
            after,
            Selection {
                socket: Some("0".into()),
                ..selection
            },
        )
        .unwrap();
        assert!(
            socket_edit.before.is_empty()
                && socket_edit.after.is_empty()
                && socket_edit.sockets.is_none()
        );
        socket_edit.apply(&mut skeleton, &mut sockets, false);
        assert_eq!(skeleton.bones.as_ptr(), bones_ptr);
        assert_eq!(
            sockets.get("0").unwrap().local_transform,
            Transform::IDENTITY
        );
        assert_eq!(
            sockets.get("999").unwrap().local_transform,
            Transform::IDENTITY
        );
        let original_sockets = sockets.clone();
        let mut renamed = sockets.get("500").unwrap().clone();
        renamed.name = "Renamed".into();
        sockets.set(&skeleton, renamed).unwrap();
        let empty = Skeleton::default();
        let selection = Selection {
            bone: Some("500".into()),
            socket: Some("500".into()),
        };
        let rename = HierarchyEdit::between(
            "Rename socket",
            &empty,
            &empty,
            Some(original_sockets.clone()),
            &sockets,
            (selection.clone(), selection.clone()),
        )
        .unwrap();
        assert_eq!(rename.sockets.as_ref().unwrap().0.len(), 1);
        assert_eq!(rename.sockets.as_ref().unwrap().1.len(), 1);
        rename.apply(&mut skeleton, &mut sockets, false);
        assert_eq!(sockets, original_sockets);
        rename.apply(&mut skeleton, &mut sockets, true);
        let before_delete = sockets.clone();
        sockets.remove("1").unwrap();
        sockets.remove("4").unwrap();
        let deletion = HierarchyEdit::between(
            "Delete sockets",
            &empty,
            &empty,
            Some(before_delete.clone()),
            &sockets,
            (selection.clone(), selection),
        )
        .unwrap();
        assert_eq!(deletion.sockets.as_ref().unwrap().0.len(), 2);
        assert!(deletion.sockets.as_ref().unwrap().1.is_empty());
        deletion.apply(&mut skeleton, &mut sockets, false);
        assert_eq!(sockets, before_delete);
        deletion.apply(&mut skeleton, &mut sockets, true);
        assert!(sockets.get("1").is_none() && sockets.get("4").is_none());
        assert_eq!(skeleton.bones.as_ptr(), bones_ptr);
        let mut history = History::default();
        for i in 0..101 {
            history.seal();
            let before = skeleton.bones[0].clone();
            skeleton.bones[0].bind_transform.translation.x = (i + 1) as f32;
            history.push(
                HierarchyEdit::bone_transform(
                    0,
                    before,
                    skeleton.bones[0].clone(),
                    Selection {
                        bone: Some("0".into()),
                        socket: None,
                    },
                )
                .unwrap(),
            );
        }
        assert_eq!(history.len(), 100);
    }
}

#[cfg(test)]
mod shared_history_tests {
    use super::*;
    use crate::core::Transform;

    fn bone(id: &str, parent: Option<&str>) -> Bone {
        Bone {
            id: id.into(),
            name: id.into(),
            parent: parent.map(str::to_owned),
            bind_transform: Transform::IDENTITY,
        }
    }

    fn selection() -> Selection {
        Selection {
            bone: None,
            socket: None,
        }
    }

    #[test]
    fn undoing_a_move_keeps_their_rename() {
        let mut skeleton = Skeleton {
            bones: vec![bone("root", None)],
        };
        let before = skeleton.bones[0].clone();
        skeleton.bones[0].bind_transform.translation.x = 2.0;
        let edit =
            HierarchyEdit::bone_transform(0, before, skeleton.bones[0].clone(), selection())
                .unwrap();
        // Someone else renames it and adds a bone in front.
        skeleton.bones[0].name = "Hips".into();
        skeleton.bones.insert(0, bone("theirs", Some("root")));
        edit.apply(&mut skeleton, &mut Sockets::default(), false);
        assert_eq!(skeleton.bones[1].name, "Hips");
        assert_eq!(skeleton.bones[1].bind_transform, Transform::IDENTITY);
        assert_eq!(skeleton.bones[0].id, "theirs");
    }

    #[test]
    fn undoing_an_addition_keeps_a_bone_they_built_on() {
        let before = Skeleton {
            bones: vec![bone("root", None)],
        };
        let mut skeleton = before.clone();
        skeleton.add_bone(bone("mine", Some("root"))).unwrap();
        let sockets = Sockets::default();
        let edit = HierarchyEdit::between(
            "Add bone",
            &before,
            &skeleton,
            None,
            &sockets,
            (selection(), selection()),
        )
        .unwrap();
        skeleton.add_bone(bone("theirs", Some("mine"))).unwrap();
        edit.apply(&mut skeleton, &mut Sockets::default(), false);
        assert!(skeleton.bone("mine").is_some() && skeleton.bone("theirs").is_some());
        skeleton.validate().unwrap();
        skeleton.remove_subtree("theirs").unwrap();
        edit.apply(&mut skeleton, &mut Sockets::default(), false);
        assert!(skeleton.bone("mine").is_none());
    }
}
