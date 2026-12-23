//! The pointer as a knife: moved left and right it holds a vertical line, up
//! and down a horizontal one.

use crate::layout::{Area, Node, snap};

/// Of the length: 1/2 is (1, 2).
pub type Share = Option<(i32, i32)>;

pub struct Knife {
    pub node: Node,
    pub pointer: (i32, i32),
    pub vertical: bool,
    /// How far the pointer went lately, each way.
    gone: (f32, f32),
}

impl Knife {
    pub fn new(node: Node, pointer: (i32, i32)) -> Self {
        Knife {
            node,
            pointer,
            vertical: true,
            gone: (0.0, 0.0),
        }
    }

    pub fn moved(&mut self, to: (i32, i32)) {
        let went = |a: i32, b: i32| (a - b).abs() as f32;
        self.gone.0 = self.gone.0 * 0.9 + went(to.0, self.pointer.0);
        self.gone.1 = self.gone.1 * 0.9 + went(to.1, self.pointer.1);
        // Not at once, for the line not to jump at a slanting move.
        let (one, other) = if self.vertical {
            self.gone
        } else {
            (self.gone.1, self.gone.0)
        };
        if other > one * 1.5 && other > 4.0 {
            self.vertical = !self.vertical;
        }
        self.pointer = to;
    }

    /// The area under the pointer, where the cut goes, and its share.
    pub fn place(&self) -> Option<(Area, i32, Share)> {
        let (x, y) = self.pointer;
        let area = self.node.areas().into_iter().find(|a| a.has(x, y))?;
        let (at, share) = if self.vertical {
            snap(area.x, area.w, x)
        } else {
            snap(area.y, area.h, y)
        };
        Some((area, at, share))
    }

    pub fn cut(&mut self, at: (i32, i32)) {
        self.pointer = at;
        if let Some((_, place, _)) = self.place() {
            self.node.cut(at, self.vertical, place);
        }
    }

    pub fn join(&mut self, at: (i32, i32)) {
        self.node.join(at);
    }
}
