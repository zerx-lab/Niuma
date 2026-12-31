//! The version of this app and whether there is a newer one to download.

use brayer::ui::{Document, NodeId};
use niuma_hub::{Release, newer};

use super::form;
use crate::{
    pages::Ctx,
    shell::{Intent, Link},
    state::Command,
    text,
};

const OWN: &str = env!("CARGO_PKG_VERSION");

pub struct Version {
    link: Link,
    row: form::VersionRow,
    /// The address the download button opens.
    offered: Option<String>,
}

impl Version {
    pub fn mount(doc: &mut Document, parent: NodeId, link: &Link) -> Self {
        let card = form::group(doc, parent, text::VERSION.get(), text::VERSION_HINT.get());
        let row = form::version_row(doc, card, "version", text::VERSION_APP.get());
        let mut version = Self {
            link: link.clone(),
            row,
            offered: None,
        };
        version.buttons(doc);
        version
    }

    fn buttons(&mut self, doc: &mut Document) {
        self.row.clear(doc);
        if let Some(url) = self.offered.clone() {
            let link = self.link.clone();
            form::button(
                doc,
                self.row.actions,
                "version-download",
                text::VERSION_DOWNLOAD.get(),
                move |doc| link.send(doc, Intent::Browse(url.clone())),
            );
        }
        let (link, words) = (self.link.clone(), self.row.words);
        form::button(
            doc,
            self.row.actions,
            "version-check",
            text::VERSION_CHECK.get(),
            move |doc| {
                doc.set_text(words, &text::version(OWN, text::VERSION_CHECKING.get()));
                link.send(doc, Intent::Ask(Box::new(Command::LoadRelease)));
            },
        );
    }

    pub fn update(&mut self, doc: &mut Document, ctx: &Ctx) {
        let (remark, offered) = match &ctx.store.release {
            None => (text::VERSION_CHECKING.get().to_owned(), None),
            Some(Err(why)) => (text::failed(text::DO_CHECK_VERSION.get(), why), None),
            Some(Ok(Some(release))) if newer(&release.version, OWN) => (
                text::version_offered(&release.version),
                Some(installer(release).to_owned()),
            ),
            Some(Ok(Some(_))) => (text::VERSION_LATEST.get().to_owned(), None),
            Some(Ok(None)) => (text::VERSION_NONE.get().to_owned(), None),
        };
        doc.set_text(self.row.words, &text::version(OWN, &remark));
        if offered != self.offered {
            self.offered = offered;
            self.buttons(doc);
        }
    }
}

/// The installer for this system; the page of the release where there are
/// several to choose from, or none.
fn installer(release: &Release) -> &str {
    let system = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "macos-arm64.dmg",
        ("macos", "x86_64") => "macos-x64.dmg",
        ("android", "aarch64") => "android-arm64.apk",
        _ => return &release.page,
    };
    release
        .asset(&format!("Niuma-{}-{system}", release.version))
        .map_or(&release.page, |asset| &asset.url)
}
