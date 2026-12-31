//! Niuma's releases on GitHub, for the app and for a daemon that updates
//! itself.

use std::time::Duration;

use reqwest::{Client, StatusCode, Url, header::ACCEPT};
use semver::Version;
use serde::Deserialize;

use crate::{
    Error, Result,
    api::{client, is_local},
};

const LATEST: &str = "https://api.github.com/repos/zerx-lab/Niuma/releases/latest";
/// Another address that answers like [`LATEST`], for a fork or a test.
const OVERRIDE: &str = "NIUMA_RELEASES";
const CONNECT: Duration = Duration::from_secs(20);
/// Without a byte for this long a download is given up; one that goes on may
/// take as long as it needs.
const SILENCE: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    /// Without the `v` of its tag.
    pub version: String,
    /// The page a person reads.
    pub page: String,
    pub assets: Vec<Asset>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Asset {
    pub name: String,
    #[serde(rename = "browser_download_url")]
    pub url: String,
}

impl Release {
    pub fn asset(&self, name: &str) -> Option<&Asset> {
        self.assets.iter().find(|asset| asset.name == name)
    }
}

/// Whether version `a` comes after `b`. What is not a version is never newer.
pub fn newer(a: &str, b: &str) -> bool {
    matches!((Version::parse(a), Version::parse(b)), (Ok(a), Ok(b)) if a > b)
}

/// Where releases are published.
pub struct Releases {
    latest: String,
    http: Client,
}

impl Default for Releases {
    fn default() -> Self {
        let other = std::env::var(OVERRIDE).ok().filter(|url| !url.is_empty());
        Self::at(other.as_deref().unwrap_or(LATEST))
    }
}

impl Releases {
    pub fn at(latest: &str) -> Self {
        let local = Url::parse(latest).is_ok_and(|url| is_local(&url));
        let http = client(local)
            .connect_timeout(CONNECT)
            .read_timeout(SILENCE)
            // GitHub refuses requests without one.
            .user_agent(concat!("Niuma/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("the bundled TLS backend initializes");
        Self {
            latest: latest.to_owned(),
            http,
        }
    }

    /// The latest release; none before the first. Drafts and prereleases do
    /// not count.
    pub async fn latest(&self) -> Result<Option<Release>> {
        #[derive(Deserialize)]
        struct Answer {
            tag_name: String,
            html_url: String,
            assets: Vec<Asset>,
        }
        let answer = self
            .http
            .get(&self.latest)
            .header(ACCEPT, "application/vnd.github+json")
            .send()
            .await?;
        if answer.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let answer: Answer = serde_json::from_slice(&whole(answer).await?)
            .map_err(|error| Error::Decode(error.to_string()))?;
        Ok(Some(Release {
            version: answer.tag_name.trim_start_matches('v').to_owned(),
            page: answer.html_url,
            assets: answer.assets,
        }))
    }

    pub async fn download(&self, asset: &Asset) -> Result<Vec<u8>> {
        whole(self.http.get(&asset.url).send().await?).await
    }
}

async fn whole(answer: reqwest::Response) -> Result<Vec<u8>> {
    let status = answer.status();
    let bytes = answer.bytes().await?;
    if status.is_success() {
        return Ok(bytes.into());
    }
    // GitHub says 403 as well when an address has asked too often.
    let status = match status {
        StatusCode::FORBIDDEN => StatusCode::TOO_MANY_REQUESTS,
        other => other,
    };
    Err(Error::refused(status.as_u16(), None, &bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_compared_as_numbers() {
        assert!(newer("0.10.0", "0.9.1"));
        assert!(newer("1.0.0", "1.0.0-rc.1"));
        assert!(!newer("0.1.0", "0.1.0"));
        assert!(!newer("0.1.0", "0.2.0"));
        assert!(!newer("nightly", "0.1.0"));
    }
}
