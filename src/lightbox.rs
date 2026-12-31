//! A picture large over the whole window: fitted at first, then zoomed with the
//! wheel, a pinch, a double click, the keys or the buttons, and dragged about.

use std::{cell::Cell, rc::Rc};

use brayer::{
    icons::Icon,
    kit::{IconButton, Popover, PopoverDismiss, PopoverFocus, PopoverHandle},
    ui::{
        Document, Event, EventKind, ImageKey, Key, NodeId, PaintCx, Painted, PointerButton, Tag,
        css::{Length, Property, Value},
        gfx::{Radii, Size, Vec2},
    },
};
use niuma_github::Picture;
use stencil_media::{Look, Svg};

use crate::{
    text,
    ui::{element, text_element},
};

/// The closest a picture is looked at, in CSS px per pixel of its own.
const CLOSEST: f32 = 16.0;
/// What a press of a button or a key zooms by.
const STEP: f32 = 1.5;
/// What a pixel of the wheel's travel zooms by, as a power of e.
const WHEEL: f32 = 0.005;
/// How far an arrow key moves a zoomed picture.
const NUDGE: f32 = 64.0;
/// How far a press may stray and still be a click.
const SLOP: f32 = 4.0;

/// What there is to look at.
pub struct Shot {
    name: String,
    art: Art,
    size: Size,
}

enum Art {
    Raster(ImageKey),
    Vector(Svg),
    /// A `background-image`.
    Css(Value),
}

impl Shot {
    /// The picture of a page of GitHub; none while it is not there.
    pub fn of_picture(name: &str, picture: Picture) -> Option<Self> {
        let (art, size) = match picture {
            Picture::Ready { key, size } => (Art::Raster(key), size),
            Picture::Vector { svg } => {
                let size = svg.size();
                (Art::Vector(svg), size)
            }
            Picture::Loading { .. } | Picture::Missing => return None,
        };
        Some(Self {
            name: name.to_owned(),
            art,
            size,
        })
    }

    /// The `background-image` in `value`, `size` large.
    pub fn of_css(name: String, value: Value, size: Size) -> Self {
        Self {
            name,
            art: Art::Css(value),
            size,
        }
    }
}

/// How a zoomed picture lies in its frame.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Camera {
    /// CSS px per pixel of the picture.
    scale: f32,
    /// The picture's center, from the frame's.
    center: Vec2,
}

/// The scale at which a picture fits its frame; a small one keeps its size.
fn fitting(frame: Size, picture: Size) -> f32 {
    (frame.w / picture.w).min(frame.h / picture.h).min(1.0)
}

impl Camera {
    fn fitted(frame: Size, picture: Size) -> Self {
        Self {
            scale: fitting(frame, picture),
            center: Vec2::ZERO,
        }
    }

    /// Zoomed `by` this much, what is at `anchor` (from the frame's center)
    /// staying there; none once the picture is back to fitting.
    fn zoomed(self, frame: Size, picture: Size, by: f32, anchor: Vec2) -> Option<Self> {
        let fit = fitting(frame, picture);
        let scale = (self.scale * by).min(CLOSEST);
        if scale <= fit * 1.001 {
            return None;
        }
        let ratio = scale / self.scale;
        let center = Vec2::new(
            anchor.x - (anchor.x - self.center.x) * ratio,
            anchor.y - (anchor.y - self.center.y) * ratio,
        );
        Some(Self { scale, center }.held(frame, picture))
    }

    fn moved(self, frame: Size, picture: Size, by: Vec2) -> Self {
        let center = Vec2::new(self.center.x + by.x, self.center.y + by.y);
        Self { center, ..self }.held(frame, picture)
    }

    /// No edge leaves the frame's while the picture is larger; a side that
    /// fits stays in the middle.
    fn held(self, frame: Size, picture: Size) -> Self {
        let slack = |picture: f32, frame: f32| ((picture * self.scale - frame) / 2.0).max(0.0);
        let (x, y) = (slack(picture.w, frame.w), slack(picture.h, frame.h));
        let center = Vec2::new(self.center.x.clamp(-x, x), self.center.y.clamp(-y, y));
        Self { center, ..self }
    }
}

/// Draws a picture that is no `background-image`, as `object-fit` lays it.
struct Drawn {
    art: Art,
    size: Size,
}

impl Painted for Drawn {
    fn paint(&mut self, cx: &mut PaintCx<'_>) {
        let rect = cx.object_rect(self.size).raw();
        match &self.art {
            Art::Raster(key) => {
                if let Some(image) = cx.image(*key) {
                    cx.scene
                        .image(rect, Radii::ZERO, image, 1.0, cx.image_sampling());
                }
            }
            Art::Vector(svg) => svg.drawing().draw(cx.scene, rect, &Look::default()),
            Art::Css(_) => {}
        }
    }
}

/// The open picture, on the document's root.
struct Open(PopoverHandle);

struct Viewer {
    frame: NodeId,
    picture: NodeId,
    level: NodeId,
    size: Size,
    /// None while the picture is fitted.
    camera: Cell<Option<Camera>>,
    /// Where the pointer went down, where it was last, and whether it moved.
    held: Cell<Option<(Vec2, bool)>>,
}

impl Viewer {
    fn frame(&self, doc: &mut Document) -> Size {
        let rect = doc.rect(self.frame).raw();
        Size::new(rect.w, rect.h)
    }

    fn camera(&self, doc: &mut Document) -> Camera {
        let frame = self.frame(doc);
        self.camera
            .get()
            .unwrap_or_else(|| Camera::fitted(frame, self.size))
    }

    /// A point of the window from the frame's center.
    fn offset(&self, doc: &mut Document, x: f32, y: f32) -> Vec2 {
        let rect = doc.rect(self.frame).raw();
        Vec2::new(x - rect.x - rect.w / 2.0, y - rect.y - rect.h / 2.0)
    }

    fn zoom(&self, doc: &mut Document, by: f32, anchor: Vec2) {
        let (frame, camera) = (self.frame(doc), self.camera(doc));
        self.camera.set(camera.zoomed(frame, self.size, by, anchor));
        self.draw(doc);
    }

    fn pan(&self, doc: &mut Document, by: Vec2) {
        let frame = self.frame(doc);
        if let Some(camera) = self.camera.get() {
            self.camera.set(Some(camera.moved(frame, self.size, by)));
            self.draw(doc);
        }
    }

    fn fit(&self, doc: &mut Document) {
        self.camera.set(None);
        self.draw(doc);
    }

    /// Between fitted and the picture's own size, or twice that where it is
    /// shown at its own size already.
    fn toggle(&self, doc: &mut Document, anchor: Vec2) {
        if self.camera.get().is_some() {
            self.fit(doc);
            return;
        }
        let fit = self.camera(doc).scale;
        let to = if fit < 0.99 { 1.0 } else { 2.0 };
        self.zoom(doc, to / fit, anchor);
    }

    /// Whether the picture is at this point, from the frame's center.
    fn covers(&self, doc: &mut Document, at: Vec2) -> bool {
        let Camera { scale, center } = self.camera(doc);
        (at.x - center.x).abs() <= self.size.w * scale / 2.0
            && (at.y - center.y).abs() <= self.size.h * scale / 2.0
    }

    /// Fitted, the stylesheet lays the picture out, whatever becomes of the
    /// window; zoomed, it lies where the camera says.
    fn draw(&self, doc: &mut Document) {
        let camera = self.camera.get();
        doc.toggle_class(self.frame, "zoomed", camera.is_some());
        let px = |length: f32| Value::Length(Length::Px(length));
        let Some(Camera { scale, center }) = camera else {
            doc.style(self.picture)
                .clear(Property::Left)
                .clear(Property::Top)
                .clear(Property::Width)
                .clear(Property::Height)
                .set(Property::MaxWidth, px(self.size.w))
                .set(Property::MaxHeight, px(self.size.h));
            doc.set_text(self.level, text::ZOOM_FITTED.get());
            return;
        };
        let frame = self.frame(doc);
        let (w, h) = (self.size.w * scale, self.size.h * scale);
        doc.style(self.picture)
            .clear(Property::MaxWidth)
            .clear(Property::MaxHeight)
            .set(Property::Left, px((frame.w - w) / 2.0 + center.x))
            .set(Property::Top, px((frame.h - h) / 2.0 + center.y))
            .set(Property::Width, px(w))
            .set(Property::Height, px(h));
        doc.set_text(self.level, &format!("{:.0}%", scale * 100.0));
    }

    fn wheel(&self, doc: &mut Document, ev: &mut Event) {
        ev.prevent();
        ev.stop();
        // A mouse's wheel zooms; two fingers on a trackpad move the picture.
        if ev.precise && !ev.mods.primary && !ev.mods.secondary {
            self.pan(doc, Vec2::new(-ev.delta.x, -ev.delta.y));
        } else {
            let anchor = self.offset(doc, ev.x, ev.y);
            self.zoom(doc, (-ev.delta.y * WHEEL).exp(), anchor);
        }
    }

    fn key(&self, doc: &mut Document, ev: &mut Event) {
        if ev.mods.alt {
            return;
        }
        match ev.key {
            Some(Key::Char('+' | '=')) => self.zoom(doc, STEP, Vec2::ZERO),
            Some(Key::Char('-' | '_')) => self.zoom(doc, 1.0 / STEP, Vec2::ZERO),
            Some(Key::Char('0')) => self.fit(doc),
            Some(Key::Left) => self.pan(doc, Vec2::new(NUDGE, 0.0)),
            Some(Key::Right) => self.pan(doc, Vec2::new(-NUDGE, 0.0)),
            Some(Key::Up) => self.pan(doc, Vec2::new(0.0, NUDGE)),
            Some(Key::Down) => self.pan(doc, Vec2::new(0.0, -NUDGE)),
            _ => return,
        }
        ev.prevent();
        ev.stop();
    }
}

/// Shows `shot` over the window, in place of one already shown.
pub fn open(doc: &mut Document, shot: Shot) {
    if shot.size.w < 1.0 || shot.size.h < 1.0 {
        return;
    }
    close(doc);
    let layer = Popover::new()
        .dismiss(PopoverDismiss::Modal)
        .focus(PopoverFocus::Restore)
        .open_window_with(doc, |doc| {
            let root = doc.root();
            doc.take_state::<Open>(root);
        });
    doc.add_class(layer.root, "lb-host");
    if let Some(backdrop) = doc.parent(layer.root) {
        doc.add_class(backdrop, "lb-layer");
    }
    let document = doc.root();
    doc.set_state(document, Open(layer));

    let name = if shot.name.is_empty() {
        text::PICTURE.get()
    } else {
        &shot.name
    };
    let root = element(doc, layer.root, Tag::Div, "lb");
    doc.set_attr(root, "id", "lightbox");
    doc.set_attr(root, "data-theme", "dark");
    doc.set_attr(root, "role", "dialog");
    doc.set_attr(root, "aria-label", name.to_owned());
    doc.set_attr(root, "tabindex", "-1");
    let bar = element(doc, root, Tag::Div, "lb-bar");
    text_element(doc, bar, Tag::Span, "lb-name", name);
    let button = |doc: &mut Document, id: &'static str, icon, label: &'static str| {
        let node = doc.mount_component::<IconButton>(
            bar,
            IconButton::default().icon(icon).label(label).title(label),
        );
        doc.set_attr(node, "id", id);
        node
    };
    let smaller = button(doc, "lightbox-out", Icon::Minus, text::ZOOM_OUT.get());
    let level = element(doc, bar, Tag::Button, "lb-level");
    doc.set_attr(level, "id", "lightbox-level");
    doc.set_attr(level, "title", text::ZOOM_FIT.get());
    let larger = button(doc, "lightbox-in", Icon::Plus, text::ZOOM_IN.get());
    let done = button(doc, "lightbox-close", Icon::X, text::CLOSE.get());

    let frame = element(doc, root, Tag::Div, "lb-frame");
    let picture = element(doc, frame, Tag::Div, "lb-picture");
    doc.set_attr(picture, "role", "img");
    doc.set_attr(picture, "aria-label", name.to_owned());
    let Shot { art, size, .. } = shot;
    if let Art::Css(value) = art {
        doc.style(picture).set(Property::BackgroundImage, value);
    } else {
        doc.set_painted(picture, Drawn { art, size });
    }

    let viewer = Rc::new(Viewer {
        frame,
        picture,
        level,
        size,
        camera: Cell::default(),
        held: Cell::default(),
    });
    viewer.draw(doc);
    doc.on(done, EventKind::Click, |doc, _| close(doc));
    let on = |doc: &mut Document,
              node: NodeId,
              kind: EventKind,
              act: fn(&Viewer, &mut Document, &mut Event)| {
        let viewer = viewer.clone();
        doc.on(node, kind, move |doc, ev| act(&viewer, doc, ev));
    };
    on(doc, smaller, EventKind::Click, |viewer, doc, _| {
        viewer.zoom(doc, 1.0 / STEP, Vec2::ZERO);
    });
    on(doc, larger, EventKind::Click, |viewer, doc, _| {
        viewer.zoom(doc, STEP, Vec2::ZERO);
    });
    on(doc, level, EventKind::Click, |viewer, doc, _| {
        viewer.toggle(doc, Vec2::ZERO);
    });
    on(doc, root, EventKind::KeyDown, Viewer::key);
    // The margin around the frame.
    doc.on(root, EventKind::Click, move |doc, ev| {
        if ev.target == root {
            close(doc);
        }
    });
    on(doc, frame, EventKind::Wheel, Viewer::wheel);
    on(doc, frame, EventKind::Magnify, |viewer, doc, ev| {
        ev.prevent();
        ev.stop();
        let anchor = viewer.offset(doc, ev.x, ev.y);
        viewer.zoom(doc, ev.scale, anchor);
    });
    for kind in [EventKind::DblClick, EventKind::SmartMagnify] {
        on(doc, frame, kind, |viewer, doc, ev| {
            ev.stop();
            let anchor = viewer.offset(doc, ev.x, ev.y);
            viewer.toggle(doc, anchor);
        });
    }
    on(doc, frame, EventKind::PointerDown, |viewer, doc, ev| {
        if ev.button == PointerButton::Primary {
            ev.prevent();
            ev.stop();
            viewer.held.set(Some((Vec2::new(ev.x, ev.y), false)));
            doc.set_pointer_capture(viewer.frame);
        }
    });
    on(doc, frame, EventKind::PointerMove, |viewer, doc, ev| {
        let Some((last, moved)) = viewer.held.get() else {
            return;
        };
        let by = Vec2::new(ev.x - last.x, ev.y - last.y);
        if moved || by.x.hypot(by.y) > SLOP {
            viewer.held.set(Some((Vec2::new(ev.x, ev.y), true)));
            viewer.pan(doc, by);
        }
    });
    on(doc, frame, EventKind::PointerCancel, |viewer, _, _| {
        viewer.held.set(None);
    });
    on(doc, frame, EventKind::PointerUp, |viewer, doc, ev| {
        // A click beside the picture is done with it.
        if let Some((_, false)) = viewer.held.take() {
            let at = viewer.offset(doc, ev.x, ev.y);
            if !viewer.covers(doc, at) {
                close(doc);
            }
        }
    });
}

/// Takes the picture away, if one is shown.
pub fn close(doc: &mut Document) {
    let root = doc.root();
    if let Some(Open(layer)) = doc.take_state::<Open>(root) {
        layer.close(doc);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: Size = Size {
        w: 1000.0,
        h: 600.0,
    };
    const WIDE: Size = Size {
        w: 4000.0,
        h: 1200.0,
    };

    #[test]
    fn a_picture_fits_and_a_small_one_keeps_its_size() {
        assert_eq!(fitting(FRAME, WIDE), 0.25);
        assert_eq!(fitting(FRAME, Size::new(64.0, 64.0)), 1.0);
    }

    #[test]
    fn zooming_keeps_what_is_under_the_pointer() {
        let anchor = Vec2::new(200.0, 60.0);
        let fitted = Camera::fitted(FRAME, WIDE);
        let near = fitted.zoomed(FRAME, WIDE, 8.0, anchor).expect("zoomed");
        assert_eq!(near.scale, 2.0);
        let point = |camera: Camera| {
            (
                (anchor.x - camera.center.x) / camera.scale,
                (anchor.y - camera.center.y) / camera.scale,
            )
        };
        assert_eq!(point(near), point(fitted));
    }

    #[test]
    fn zooming_stops_close_up_and_goes_back_to_fitted() {
        let fitted = Camera::fitted(FRAME, WIDE);
        let near = fitted
            .zoomed(FRAME, WIDE, 1000.0, Vec2::ZERO)
            .expect("zoomed");
        assert_eq!(near.scale, CLOSEST);
        assert_eq!(near.zoomed(FRAME, WIDE, 0.0001, Vec2::ZERO), None);
    }

    #[test]
    fn a_dragged_picture_does_not_leave_the_frame() {
        let camera = Camera {
            scale: 0.5,
            center: Vec2::ZERO,
        };
        // 2000 by 600: it can go 500 to either side and not up or down.
        let moved = camera.moved(FRAME, WIDE, Vec2::new(9000.0, 9000.0));
        assert_eq!((moved.center.x, moved.center.y), (500.0, 0.0));
    }
}
