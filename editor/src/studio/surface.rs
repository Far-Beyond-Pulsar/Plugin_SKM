//! The studio's canvases: the shared timeline surface, which animation assets can
//! be dragged onto.

use gpui::SharedString;
pub use ui::timeline::{
    alpha, hex, mix, segment_distance, to_hsla, Align, Area, Ev, HitKey, Painter, Pointer, Pt,
    Rgba4, ORANGE,
};

/// An animation asset dragged out of the Assets tab.
#[derive(Clone, Debug)]
pub struct AssetDrag {
    pub id: String,
    pub name: SharedString,
    pub kind: &'static str,
    pub duration: f32,
}

pub type Canvas2d<E> = ui::timeline::Canvas2d<E, AssetDrag>;
pub type CanvasSpec<E> = ui::timeline::CanvasSpec<E, AssetDrag>;
