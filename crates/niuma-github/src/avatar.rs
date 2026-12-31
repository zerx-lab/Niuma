//! Author avatars: an initials disc on a per-person gradient (the kit's
//! presence avatars), replaced by the person's GitHub picture once it
//! landed ([`Images`]).

use stencil_ui::{Document, NodeId, PaintCx, Painted, Props, RetainedComponent, gfx};

use crate::images::{Images, Revision};

/// The address of `login`'s picture; a bot's is its app's.
pub(crate) fn url(login: &str) -> String {
    let login = login.strip_prefix("app/").unwrap_or(login);
    let login = login.strip_suffix("[bot]").unwrap_or(login);
    format!("https://github.com/{login}.png?size=80")
}

/// Retained author avatar disc component.
#[derive(Clone, Props)]
pub(crate) struct AuthorAvatar {
    /// Author display name (used for initials and tooltip).
    #[prop(into)]
    pub name: String,
    /// Where their picture is; empty when they have none.
    #[prop(into)]
    pub picture: String,
    /// The tooltip.
    #[prop(into)]
    pub title: String,
    /// Extra CSS classes (e.g. `"sm"`, `"lg"`).
    #[prop(into)]
    pub class: String,
    /// The pictures.
    pub images: Images,
}

/// Live state for a mounted [`AuthorAvatar`].
pub(crate) struct AuthorAvatarState {
    props: AuthorAvatar,
}

fn kit_avatar(props: &AuthorAvatar) -> stencil_kit::Avatar {
    stencil_kit::Avatar::new(stencil_kit::initials(&props.name))
        .kind(stencil_kit::AvatarKind::Disc)
        .class(format!("av-img {}", props.class))
        .title(props.title.clone())
}

/// Paints `root`'s disc with the picture at `url`.
fn paint(doc: &mut Document, root: NodeId, images: &Images, url: &str) {
    doc.set_painted(
        root,
        Disc {
            images: images.clone(),
            url: url.to_owned(),
        },
    );
}

impl RetainedComponent for AuthorAvatar {
    type Action = std::convert::Infallible;
    type Props<'a> = Self;
    type State = AuthorAvatarState;

    fn mount(doc: &mut Document, parent: NodeId, props: Self) -> (NodeId, AuthorAvatarState) {
        let root = doc.mount_component::<stencil_kit::Avatar>(parent, kit_avatar(&props));
        paint(doc, root, &props.images, &props.picture);
        (root, AuthorAvatarState { props })
    }

    fn patch(doc: &mut Document, root: NodeId, state: &mut AuthorAvatarState, props: Self) {
        if state.props.class != props.class {
            for token in state.props.class.split_whitespace() {
                doc.remove_class(root, token);
            }
        }
        if state.props.picture != props.picture {
            paint(doc, root, &props.images, &props.picture);
        }
        doc.patch_component::<stencil_kit::Avatar>(root, kit_avatar(&props));
        state.props = props;
    }

    fn render(doc: &mut Document, root: NodeId, state: &mut AuthorAvatarState) {
        let _ = doc.use_context::<Revision>(root);
        let has_img = state.props.images.uploaded(&state.props.picture).is_some();
        doc.toggle_class(root, "has-img", has_img);
        doc.mark_paint(root);
    }
}

/// One disc's picture, once uploaded.
struct Disc {
    images: Images,
    url: String,
}

impl Painted for Disc {
    fn paint(&mut self, cx: &mut PaintCx<'_>) {
        let Some(key) = self.images.uploaded(&self.url) else {
            return;
        };
        let Some(image) = cx.image(key) else {
            return;
        };
        let size = cx.content.raw().w.min(cx.content.raw().h);
        let rect =
            gfx::Rect::from_origin_size(cx.content.raw().origin(), gfx::Size::new(size, size));
        cx.scene.image(
            rect,
            gfx::Radii::all(size / 2.0),
            image,
            1.0,
            gfx::Sampling::Linear,
        );
    }
}
