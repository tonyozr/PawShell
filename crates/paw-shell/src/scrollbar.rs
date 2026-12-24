//! A thin scrollbar: GPUI scrolls without painting one. It lies in the
//! right padding of what it scrolls, and only while that overflows.

use gpui::{
    AppContext as _, Context, DispatchPhase, Entity, InteractiveElement, IntoElement, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Point, Render,
    ScrollHandle, Styled, Window, WindowAppearance, canvas, div, hsla, point,
    prelude::FluentBuilder, px,
};

const THUMB_MIN: f32 = 28.;
const THUMB_W: f32 = 4.;
const THUMB_INSET: f32 = 4.;
/// Space the thumb keeps clear of the top and bottom.
const THUMB_EDGE: f32 = 6.;

/// A child of the window's root, after what it scrolls: it places itself by
/// the window's coordinates.
pub struct Scrollbar {
    handle: ScrollHandle,
    /// The padding it lies in; a press anywhere there is for it.
    lane: f32,
    /// While dragged: where in the thumb the pointer grabbed (px below its
    /// top), so the thumb stays under the cursor.
    grab: Option<f32>,
    /// The height shown and the height hidden that it was last drawn for.
    drawn: (Pixels, Pixels),
}

impl Scrollbar {
    pub fn new<V>(lane: f32, cx: &mut Context<V>) -> Entity<Scrollbar> {
        cx.new(|_| Scrollbar {
            handle: ScrollHandle::new(),
            lane,
            grab: None,
            drawn: Default::default(),
        })
    }

    /// For `track_scroll` of what is scrolled.
    pub fn handle(&self) -> &ScrollHandle {
        &self.handle
    }

    fn extent(&self) -> (Pixels, Pixels) {
        (self.handle.bounds().size.height, self.handle.max_offset().y)
    }

    fn thumb(&self) -> Option<Thumb> {
        let (viewport, max) = self.extent();
        thumb(viewport.into(), max.into(), self.handle.offset().y.into())
    }

    /// On the thumb, drag from that spot; beside it, jump so the thumb's
    /// middle meets the pointer.
    fn press(&mut self, at: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(thumb) = self.thumb() else {
            return;
        };
        let local = f32::from(at.y - self.handle.bounds().origin.y);
        let grab = if local >= thumb.top && local <= thumb.top + thumb.height {
            local - thumb.top
        } else {
            thumb.height * 0.5
        };
        self.grab = Some(grab);
        self.drag(at, cx);
    }

    fn drag(&mut self, at: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(grab) = self.grab else {
            return;
        };
        let top = f32::from(at.y - self.handle.bounds().origin.y) - grab;
        let (viewport, max) = self.extent();
        if let Some(y) = offset_from_thumb(viewport.into(), max.into(), top) {
            self.handle.set_offset(point(px(0.), px(y)));
            cx.notify();
        }
    }

    /// Draws again when what is scrolled has come out another height: the
    /// thumb is placed by the frame before.
    fn watch(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let bar = cx.entity();
        canvas(
            move |_, _, cx| {
                bar.update(cx, |bar, cx| {
                    if bar.extent() != bar.drawn {
                        cx.notify();
                    }
                });
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size(px(0.))
    }

    /// Dragged, it follows the pointer all over the window and outside it.
    fn follow(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let bar = cx.entity();
        canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                let on_move = bar.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble {
                        on_move.update(cx, |bar, cx| {
                            if event.pressed_button == Some(MouseButton::Left) {
                                bar.drag(event.position, cx);
                            } else {
                                bar.grab = None;
                                cx.notify();
                            }
                        });
                    }
                });
                window.on_mouse_event(move |event: &MouseUpEvent, _, _, cx| {
                    if event.button == MouseButton::Left {
                        bar.update(cx, |bar, cx| {
                            bar.grab = None;
                            cx.notify();
                        });
                    }
                });
            },
        )
        .absolute()
        .size(px(0.))
    }
}

impl Render for Scrollbar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.drawn = self.extent();
        let dark = matches!(
            crate::theme::appearance(window),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        );
        let (idle, hot) = if dark {
            (hsla(0., 0., 1., 0.38), hsla(0., 0., 1., 0.62))
        } else {
            (hsla(0., 0., 0., 0.32), hsla(0., 0., 0., 0.52))
        };
        let bounds = self.handle.bounds();
        let held = self.grab.is_some();
        div()
            .absolute()
            .top(bounds.origin.y)
            .left(bounds.right() - px(self.lane))
            .w(px(self.lane))
            .h(bounds.size.height)
            .child(self.watch(cx))
            .when(held, |d| d.child(self.follow(cx)))
            .when_some(self.thumb(), |d, thumb| {
                d.child(
                    div()
                        .id("scrollbar")
                        .group("scrollbar")
                        // Clicks land here; the wheel still scrolls what is
                        // beneath.
                        .block_mouse_except_scroll()
                        .size_full()
                        .child(
                            div()
                                .absolute()
                                .top(px(thumb.top))
                                .right(px(THUMB_INSET))
                                .w(px(THUMB_W))
                                .h(px(thumb.height))
                                .rounded_full()
                                .bg(if held { hot } else { idle })
                                .group_hover("scrollbar", move |s| s.bg(hot)),
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|bar, event: &MouseDownEvent, _, cx| {
                                bar.press(event.position, cx);
                            }),
                        ),
                )
            })
    }
}

/// Where the thin scrollbar's thumb sits in the list. `None` when the list
/// fits, so no bar is drawn.
struct Thumb {
    top: f32,
    height: f32,
}

fn thumb_metrics(viewport: f32, max_offset: f32) -> Option<(f32, f32)> {
    let lane = viewport - THUMB_EDGE * 2.;
    if lane < 8. || max_offset < 1. {
        return None;
    }
    let content = viewport + max_offset;
    let height = (viewport * viewport / content).clamp(THUMB_MIN.min(lane), lane);
    Some((height, lane - height))
}

fn thumb(viewport: f32, max_offset: f32, offset: f32) -> Option<Thumb> {
    let (height, travel) = thumb_metrics(viewport, max_offset)?;
    let shown = (-offset).clamp(0., max_offset);
    let top = THUMB_EDGE
        + if travel <= 0. {
            0.
        } else {
            shown / max_offset * travel
        };
    Some(Thumb { top, height })
}

/// Scroll offset (negative, as GPUI keeps it) that puts the thumb at `top`.
fn offset_from_thumb(viewport: f32, max_offset: f32, top: f32) -> Option<f32> {
    let (_, travel) = thumb_metrics(viewport, max_offset)?;
    if travel <= 0. {
        return Some(0.);
    }
    let fraction = ((top - THUMB_EDGE) / travel).clamp(0., 1.);
    Some(-fraction * max_offset)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrollbar_hidden_when_the_list_fits() {
        assert!(thumb(500., 0., 0.).is_none());
        assert!(thumb(500., 0.4, 0.).is_none());
    }

    #[test]
    fn scrollbar_tracks_the_list() {
        let viewport = 500.;
        let max = 1000.;
        let top = thumb(viewport, max, 0.).unwrap();
        assert_eq!(top.top, THUMB_EDGE);
        let bottom = thumb(viewport, max, -max).unwrap();
        let (_, travel) = thumb_metrics(viewport, max).unwrap();
        assert!((bottom.top - (THUMB_EDGE + travel)).abs() < 0.01);
        // Dragging the thumb back to where it was restores the offset.
        let at = thumb(viewport, max, -400.).unwrap();
        let back = offset_from_thumb(viewport, max, at.top).unwrap();
        assert!((back + 400.).abs() < 0.01);
    }

    #[test]
    fn scrollbar_thumb_stays_short_of_the_lane() {
        let viewport = 400.;
        let huge = thumb(viewport, 20_000., 0.).unwrap();
        assert!((huge.height - THUMB_MIN).abs() < 0.01);
        let lane = viewport - THUMB_EDGE * 2.;
        assert!(huge.height <= lane);
    }
}
