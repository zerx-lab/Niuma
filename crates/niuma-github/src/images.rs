//! Pictures: the avatars and the `http(s)` images Markdown bodies name,
//! downloaded and decoded on a thread each, uploaded on the UI thread when
//! the pane next refreshes. A pane answering from fixtures fetches nothing:
//! its people are nobody's, and their discs keep their initials.

use std::{cell::RefCell, rc::Rc, time::Duration};

use brayer::window::Wake;
use stencil_hash::HashMap;
use stencil_image::{Format, Limits, PremulBitmap};
use stencil_markdown_view::{MarkdownView, Picture};
use stencil_media::{Svg, SvgFonts};
use stencil_thread::{Builder, Qos};
use stencil_ui::{
    Document, ImageKey, NodeId,
    gfx::{self, ImageData, ImageFormat},
};

/// The largest image side uploaded; bigger rasters are halved until they
/// fit (they still show at their natural CSS size).
const MAX_SIDE: u32 = 4096;

/// What raster decoders accept.
const LIMITS: Limits = Limits {
    side: 32_768,
    pixels: 64 * 1024 * 1024,
};

/// The largest download read.
const MAX_BYTES: u64 = 32 * 1024 * 1024;

/// How long a download may take, headers and body.
const FETCH_TIMEOUT: Duration = Duration::from_secs(20);

/// The revision of the pictures, on the pane's root: what draws them renders
/// again when it moves.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Revision(pub u64);

/// A worker's decoded image.
enum Decoded {
    /// Premultiplied RGBA pixels and their natural CSS size.
    Raster(ImageData, gfx::Size),
    /// Retained SVG commands.
    Vector(Svg),
}

/// Shows a picture large, given its name.
type OpenImage = Rc<dyn Fn(&mut Document, &str, Picture)>;

/// Where a picture stands.
enum Slot {
    /// Out at a worker.
    Loading,
    /// Uploaded, and its natural size.
    Ready(ImageKey, gfx::Size),
    /// Retained SVG document.
    Vector(Svg),
    /// Unreadable.
    Missing,
}

/// The cache's state.
struct State {
    /// Whether pictures are fetched at all.
    online: bool,
    /// Shows a clicked picture large.
    open: Option<OpenImage>,
    /// Pictures by address.
    entries: HashMap<String, Slot>,
    /// Workers send here.
    tx: flume::Sender<(String, Result<Decoded, String>)>,
    /// Downloads in.
    rx: flume::Receiver<(String, Result<Decoded, String>)>,
    /// Wakes the window when a download is done.
    wake: Wake,
    /// Bumped whenever a picture lands.
    revision: u64,
}

impl State {
    /// Starts the download of `url`, an SVG's `<text>` drawn with `fonts`;
    /// false when it is not one this cache fetches.
    fn start(&mut self, url: &str, fonts: Option<SvgFonts>) -> bool {
        if !self.online || !(url.starts_with("https://") || url.starts_with("http://")) {
            return false;
        }
        let (tx, wake) = (self.tx.clone(), self.wake.clone());
        let at = url.to_owned();
        let spawned = Builder::new("github-image", Qos::Utility).spawn(move || {
            let result = download(&at).and_then(|bytes| decode(&bytes, fonts.as_ref()));
            let _ = tx.send((at, result));
            wake.wake();
        });
        if let Err(error) = &spawned {
            tracing::warn!(%error, "cannot start an image download");
            return false;
        }
        self.entries.insert(url.to_owned(), Slot::Loading);
        true
    }
}

/// A pane's pictures (clones share them).
#[derive(Clone)]
pub(crate) struct Images(Rc<RefCell<State>>);

/// A cache that fetches nothing: what a disc holds before it is given the
/// pane's.
impl Default for Images {
    fn default() -> Self {
        Self::new(false, None)
    }
}

impl Images {
    /// An empty cache; one not `online` fetches nothing. A click on one of
    /// its pictures goes to `open`.
    pub fn new(online: bool, open: Option<OpenImage>) -> Self {
        let (tx, rx) = flume::unbounded();
        Self(Rc::new(RefCell::new(State {
            online,
            open,
            entries: HashMap::default(),
            tx,
            rx,
            wake: Wake::default(),
            revision: 0,
        })))
    }

    /// Sets what wakes the window when a picture lands.
    pub fn set_wake(&self, wake: Wake) {
        self.0.borrow_mut().wake = wake;
    }

    /// Bumped whenever a picture lands.
    pub fn revision(&self) -> u64 {
        self.0.borrow().revision
    }

    /// What the picture at `url` shows now; a first ask starts its download.
    pub fn picture(&self, doc: &mut Document, url: &str) -> Picture {
        let mut state = self.0.borrow_mut();
        if let Some(slot) = state.entries.get(url) {
            return match slot {
                Slot::Loading => Picture::Loading { size: None },
                &Slot::Ready(key, size) => Picture::Ready { key, size },
                Slot::Vector(svg) => Picture::Vector { svg: svg.clone() },
                Slot::Missing => Picture::Missing,
            };
        }
        if state.start(url, Some(SvgFonts::of(&mut doc.fonts))) {
            Picture::Loading { size: None }
        } else {
            Picture::Missing
        }
    }

    /// Starts the download of the raster at `url`, unless it is cached.
    pub fn fetch(&self, url: &str) {
        let mut state = self.0.borrow_mut();
        if !state.entries.contains_key(url) {
            state.start(url, None);
        }
    }

    /// The upload of the raster at `url`, once it landed.
    pub fn uploaded(&self, url: &str) -> Option<ImageKey> {
        match self.0.borrow().entries.get(url) {
            Some(&Slot::Ready(key, _)) => Some(key),
            _ => None,
        }
    }

    /// `view` drawing its `http(s)` images from this cache.
    pub fn wire(&self, view: MarkdownView) -> MarkdownView {
        let open = self.0.borrow().open.clone();
        let images = self.clone();
        let view = view
            .on_image(move |doc: &mut Document, src: &str| images.picture(doc, src.trim()).into());
        let Some(open) = open else {
            return view;
        };
        let images = self.clone();
        view.on_image_zoom(move |doc, image| {
            let picture = images.picture(doc, image.src.trim());
            open(doc, image.name, picture);
        })
    }

    /// Uploads what landed and tells what draws it, under `root`; true when
    /// anything did.
    pub fn poll(&self, doc: &mut Document, root: NodeId) -> bool {
        let mut state = self.0.borrow_mut();
        let mut landed = false;
        while let Ok((url, result)) = state.rx.try_recv() {
            // Released since it was asked for.
            let Some(slot) = state.entries.get_mut(&url) else {
                continue;
            };
            *slot = match result {
                Ok(Decoded::Raster(data, size)) => {
                    let owner = doc.body();
                    Slot::Ready(doc.add_mipmapped_image_for(owner, data), size)
                }
                Ok(Decoded::Vector(svg)) => Slot::Vector(svg),
                Err(error) => {
                    tracing::debug!(%url, %error, "image unreadable");
                    Slot::Missing
                }
            };
            landed = true;
        }
        if landed && doc.contains(root) {
            state.revision += 1;
            doc.provide(root, Revision(state.revision));
        }
        landed
    }

    /// Drops every picture, once nothing shows them.
    pub fn release(&self, doc: &mut Document) {
        for (_, slot) in self.0.borrow_mut().entries.drain() {
            if let Slot::Ready(key, _) = slot {
                doc.remove_image(key);
            }
        }
    }
}

/// Downloads `url` within [`FETCH_TIMEOUT`], at most [`MAX_BYTES`].
fn download(url: &str) -> Result<Vec<u8>, String> {
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(FETCH_TIMEOUT))
        .max_redirects(5)
        .user_agent(concat!("Niuma/", env!("CARGO_PKG_VERSION")))
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        )
        .build();
    let mut response = ureq::Agent::new_with_config(config)
        .get(url)
        .call()
        .map_err(|e| e.to_string())?;
    response
        .body_mut()
        .with_config()
        .limit(MAX_BYTES)
        .read_to_vec()
        .map_err(|e| e.to_string())
}

/// Decodes one raster or retains one SVG, its `<text>` drawn with `fonts`.
fn decode(bytes: &[u8], fonts: Option<&SvgFonts>) -> Result<Decoded, String> {
    let Some(format) = Format::sniff(bytes) else {
        let svg = Svg::parse(bytes, fonts).map_err(|e| e.to_string())?;
        return Ok(Decoded::Vector(svg));
    };
    let bitmap = stencil_image::decode(format, bytes, LIMITS).map_err(|e| e.to_string())?;
    let size = gfx::Size::new(bitmap.width as f32, bitmap.height as f32);
    let mut bitmap: PremulBitmap = bitmap.premultiply();
    while bitmap.width.max(bitmap.height) > MAX_SIDE {
        bitmap = stencil_image::halve(&bitmap);
    }
    let data = ImageData {
        width: bitmap.width,
        height: bitmap.height,
        format: ImageFormat::Rgba8Premul,
        bytes: bitmap.pixels.iter().flat_map(|p| p.0).collect(),
    };
    Ok(Decoded::Raster(data, size))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clicked_picture_is_handed_over_with_its_name() {
        let shown = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&shown);
        let images = Images::new(
            false,
            Some(Rc::new(move |_, name, picture| {
                let vector = matches!(picture, Picture::Vector { .. });
                sink.borrow_mut().push((name.to_owned(), vector));
            })),
        );
        let url = "https://example.com/shot.svg";
        let drawing = br#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20"/>"#;
        let svg = Svg::parse(drawing, None).expect("an SVG");
        images
            .0
            .borrow_mut()
            .entries
            .insert(url.to_owned(), Slot::Vector(svg));

        let mut doc = Document::new();
        doc.set_viewport(400.0, 300.0, 1.0);
        let body = doc.body();
        let source = format!("![Before]({url}) ![gone](https://example.com/gone.png)");
        images
            .wire(MarkdownView::default().source(source.as_str()))
            .mount(&mut doc, body);
        let drawn = doc.query_all(".md-img.framed").expect("a selector");
        assert_eq!(drawn.len(), 1);
        doc.click(drawn[0]);
        assert_eq!(*shown.borrow(), [("Before".to_owned(), true)]);
    }
}
