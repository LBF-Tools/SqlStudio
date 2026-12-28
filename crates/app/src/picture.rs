//! A picture that is larger than its place: moving and zooming it with the mouse,
//! for everything that is drawn by hand.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Sizable as _};
use gpui_kit::*;
use std::cell::Cell;
use std::rc::Rc;

const ZOOM: (f32, f32) = (0.05, 2.0);
/// Text smaller than this cannot be read.
pub const READABLE: f32 = 0.6;

#[derive(Clone, Copy)]
struct Drag {
    mouse: Point<Pixels>,
    from: (f32, f32),
    moved: bool,
}

/// Which part of a picture is seen.
#[derive(Clone)]
pub struct Camera {
    /// Where the picture starts inside of its area.
    pub at: (f32, f32),
    pub zoom: f32,
    drag: Option<Drag>,
    area: Rc<Cell<Bounds<Pixels>>>,
}

impl Default for Camera {
    fn default() -> Self {
        Self { at: (0.0, 0.0), zoom: 1.0, drag: None, area: Rc::default() }
    }
}

impl Camera {
    /// Back to the beginning.
    pub fn reset(&mut self) {
        (self.at, self.zoom) = ((0.0, 0.0), 1.0);
    }

    /// Shows all of a picture of this size. Returns false if its place is not known
    /// yet, because nothing was drawn there.
    pub fn fit(&mut self, (all_w, all_h): (f32, f32)) -> bool {
        let (w, h) = self.size();
        if w <= 0.0 || h <= 0.0 {
            return false;
        }
        if all_w > 0.0 && all_h > 0.0 {
            (self.zoom, self.at) = ((w / all_w).min(h / all_h).clamp(ZOOM.0, 1.0), (0.0, 0.0));
        }
        true
    }

    /// Where a point of the picture is inside of the area.
    pub fn seen(&self, (x, y): (f32, f32)) -> (f32, f32) {
        (self.at.0 + x * self.zoom, self.at.1 + y * self.zoom)
    }

    /// The point of the picture at a place in the window.
    fn point(&self, p: Point<Pixels>) -> (f32, f32) {
        let o = self.area.get().origin;
        ((f32::from(p.x - o.x) - self.at.0) / self.zoom, (f32::from(p.y - o.y) - self.at.1) / self.zoom)
    }

    pub fn is_dragged(&self) -> bool {
        self.drag.is_some_and(|d| d.moved)
    }

    fn size(&self) -> (f32, f32) {
        let area = self.area.get().size;
        (f32::from(area.width), f32::from(area.height))
    }

    /// A point of the picture in the window.
    #[cfg(test)]
    pub fn in_window(&self, p: (f32, f32)) -> Point<Pixels> {
        let ((x, y), o) = (self.seen(p), self.area.get().origin);
        point(o.x + px(x), o.y + px(y))
    }
}

/// Something that shows such a picture.
pub trait Picture: Sized + 'static {
    fn camera(&self) -> &Camera;
    fn camera_mut(&mut self) -> &mut Camera;
    /// The size of the picture without zoom.
    fn whole(&self) -> (f32, f32);
    fn handle(&self) -> &FocusHandle;
    /// Somebody clicked on this point of the picture.
    fn clicked(&mut self, at: (f32, f32), twice: bool, window: &mut Window, cx: &mut Context<Self>);

    fn move_to(&mut self, x: f32, y: f32, cx: &mut Context<Self>) {
        // Some of it always stays in sight.
        let ((w, h), (all_w, all_h), z) = (self.camera().size(), self.whole(), self.camera().zoom);
        let keep = 80.0;
        let limit = |at: f32, all: f32, area: f32| at.clamp((keep - all).min(0.0), (area - keep).max(0.0));
        self.camera_mut().at = (limit(x, all_w * z, w), limit(y, all_h * z, h));
        cx.notify();
    }

    /// Zooms while the point `x, y` of the area stays where it is.
    fn zoom_to(&mut self, zoom: f32, x: f32, y: f32, cx: &mut Context<Self>) {
        let c = self.camera_mut();
        let new = zoom.clamp(ZOOM.0, ZOOM.1);
        let (by, at) = (new / c.zoom, c.at);
        c.zoom = new;
        self.move_to(x - (x - at.0) * by, y - (y - at.1) * by, cx);
    }

    fn zoom_by(&mut self, by: f32, cx: &mut Context<Self>) {
        let ((w, h), z) = (self.camera().size(), self.camera().zoom);
        self.zoom_to(z * by, w / 2.0, h / 2.0, cx);
    }

    /// Shows all of it at once.
    fn fit(&mut self, cx: &mut Context<Self>) {
        let all = self.whole();
        self.camera_mut().fit(all);
        cx.notify();
    }

    /// Moves the picture until a part of it can be seen and read.
    fn bring(&mut self, (x, y, w, h): (f32, f32, f32, f32), gap: f32, cx: &mut Context<Self>) {
        let (area_w, area_h) = self.camera().size();
        if self.camera().zoom < READABLE {
            self.zoom_to(1.0, area_w / 2.0, area_h / 2.0, cx);
        }
        let (z, (left, top), at) = (self.camera().zoom, self.camera().seen((x, y)), self.camera().at);
        let gap = gap * z;
        let into = |at: f32, size: f32, area: f32| {
            if at < gap {
                gap - at
            } else if at + size + gap > area {
                area - size - gap - at
            } else {
                0.0
            }
        };
        self.move_to(at.0 + into(left, w * z, area_w), at.1 + into(top, h * z, area_h), cx);
    }

    /// Moves or zooms with a key. Returns whether it was one of those.
    fn zoom_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        match key {
            "+" | "=" => self.zoom_by(1.25, cx),
            "-" => self.zoom_by(0.8, cx),
            "0" => self.zoom_to(1.0, 0.0, 0.0, cx),
            _ => return false,
        }
        true
    }

    /// The place of the picture. `paint` draws it.
    fn surface(
        &self,
        id: &'static str,
        paint: impl FnOnce(Bounds<Pixels>, &mut Window, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let area = self.camera().area.clone();
        div()
            .id(id)
            .relative()
            .debug_selector(move || id.into())
            .size_full()
            .overflow_hidden()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, e: &MouseDownEvent, window, cx| {
                    window.focus(&v.handle().clone(), cx);
                    let from = v.camera().at;
                    v.camera_mut().drag = Some(Drag { mouse: e.position, from, moved: false });
                }),
            )
            .on_mouse_move(cx.listener(|v, e: &MouseMoveEvent, _, cx| {
                if e.pressed_button != Some(MouseButton::Left) {
                    v.camera_mut().drag = None;
                }
                let Some(d) = &mut v.camera_mut().drag else { return };
                let (dx, dy) = (f32::from(e.position.x - d.mouse.x), f32::from(e.position.y - d.mouse.y));
                d.moved |= dx.abs() + dy.abs() > 4.0;
                if d.moved {
                    let from = d.from;
                    v.move_to(from.0 + dx, from.1 + dy, cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|v, e: &MouseUpEvent, window, cx| {
                    if v.camera_mut().drag.take().is_some_and(|d| !d.moved) {
                        let at = v.camera().point(e.position);
                        v.clicked(at, e.click_count == 2, window, cx);
                    }
                    cx.notify();
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|v, _: &MouseUpEvent, _, cx| {
                    v.camera_mut().drag = None;
                    cx.notify();
                }),
            )
            .on_scroll(cx.listener(|v, e: &ScrollEvent, _, cx| {
                let d = e.delta.pixel_delta(px(60.0));
                let (dx, dy) = (f32::from(d.x), f32::from(d.y));
                let (at, zoom) = (v.camera().at, v.camera().zoom);
                if e.modifiers.control {
                    let o = v.camera().area.get().origin;
                    let by = if dy > 0.0 { 1.15 } else { 1.0 / 1.15 };
                    v.zoom_to(zoom * by, f32::from(e.position.x - o.x), f32::from(e.position.y - o.y), cx);
                } else if e.modifiers.shift && dx == 0.0 {
                    v.move_to(at.0 + dy, at.1, cx);
                } else {
                    v.move_to(at.0 + dx, at.1 + dy, cx);
                }
                cx.stop_propagation();
            }))
            .child(canvas(move |b, _, _| area.set(b), move |b, (), window, cx| paint(b, window, cx)).size_full())
    }

    /// The buttons in its corner.
    fn zoom_bar(&self, cx: &mut Context<Self>) -> Div {
        let button = |id: &'static str, label: &'static str| Button::new(id).label(label).small().ghost();
        div()
            .occlude()
            .absolute()
            .bottom_2()
            .left_2()
            .flex()
            .items_center()
            .gap_1()
            .px_1()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
            .text_xs()
            .child(button("zoom-out", "-").on_click(cx.listener(|v, _, _, cx| v.zoom_by(0.8, cx))))
            .child(format!("{:.0}%", self.camera().zoom * 100.0))
            .child(button("zoom-in", "+").on_click(cx.listener(|v, _, _, cx| v.zoom_by(1.25, cx))))
            .child(button("fit", "Fit").on_click(cx.listener(|v, _, _, cx| v.fit(cx))))
    }
}
