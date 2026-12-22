//! The typed selection every animation editor shares. Selecting anything an
//! editor authors (a bone, notify, sample, graph node, segment, chain, goal,
//! pose-search result) sets one of these, and the properties inspector
//! renders from it. Selection is editor state: it is never written to an
//! asset file.

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum AnimSelection {
    #[default]
    None,
    Bone {
        id: String,
    },
    Socket {
        id: String,
    },
    Notify {
        id: String,
    },
    NotifyState {
        id: String,
    },
    Curve {
        id: String,
    },
    BlendSample {
        id: String,
    },
    MontageSegment {
        track: String,
        id: String,
    },
    MontageSlot {
        track: String,
    },
    MontageSection {
        id: String,
    },
    GraphNode {
        id: String,
    },
    GraphParameter {
        name: String,
    },
    RetargetChain {
        name: String,
    },
    IkLimb {
        id: String,
    },
    PoseSource {
        id: String,
    },
    PoseChannel {
        index: usize,
    },
}

impl AnimSelection {
    #[cfg(test)]
    pub fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }
}
