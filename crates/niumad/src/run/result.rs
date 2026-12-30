//! What a run leaves: the result of an agent that could not call `finish`, and
//! the files it wants the owner to see.

use std::path::{Path, PathBuf};

use jiff::Timestamp;
use niuma_core::model::RunResult;
use tokio::fs;

use crate::{ctx::Ctx, tools::check_result};

/// The Worker takes no larger file.
const MEDIA_LIMIT: u64 = 25 * 1024 * 1024;

/// The result in the last fenced JSON block of `message`; none when there is no
/// block, `Err` when the block is not a result the daemon can act on.
pub fn fenced(message: &str, now: Timestamp) -> Option<Result<RunResult, String>> {
    let mut last = None;
    let mut open: Option<(bool, String)> = None;
    for line in message.lines() {
        let fence = line.trim_start().strip_prefix("```");
        match (&mut open, fence) {
            (None, Some(language)) => {
                let json = matches!(language.trim(), "" | "json");
                open = Some((json, String::new()));
            }
            (Some(_), Some(_)) => {
                if let Some((true, block)) = open.take()
                    && block.trim_start().starts_with('{')
                {
                    last = Some(block);
                }
            }
            (Some((_, block)), None) => {
                block.push_str(line);
                block.push('\n');
            }
            (None, None) => {}
        }
    }
    let block = last?;
    Some(
        serde_json::from_str::<RunResult>(&block)
            .map_err(|error| error.to_string())
            .and_then(|result| check_result(&result, now).map(|()| result)),
    )
}

/// Uploads the files a result names and returns their `/media/` addresses.
/// Only regular files inside `roots` go up, wherever links point.
pub async fn upload(ctx: &Ctx, roots: &[&Path], attachments: &[String]) -> Vec<String> {
    let mut urls = Vec::new();
    for name in attachments {
        let Some(path) = inside(roots, name).await else {
            tracing::warn!(file = name, "not a file of the workspace; not shown");
            continue;
        };
        let bytes = match fs::read(&path).await {
            Ok(bytes) => bytes,
            Err(error) => {
                tracing::warn!(file = name, %error, "cannot read an attachment");
                continue;
            }
        };
        match ctx.hub.upload_media(content_type(&path), bytes).await {
            Ok(url) => urls.push(url),
            Err(error) => tracing::warn!(file = name, %error, "cannot upload an attachment"),
        }
    }
    urls
}

/// The real path of `name`, relative to the first root, when it is a file
/// small enough inside one of the roots.
async fn inside(roots: &[&Path], name: &str) -> Option<PathBuf> {
    let path = fs::canonicalize(roots.first()?.join(name)).await.ok()?;
    for root in roots {
        if fs::canonicalize(root)
            .await
            .is_ok_and(|root| path.starts_with(root))
        {
            let found = fs::metadata(&path).await.ok()?;
            return (found.is_file() && found.len() <= MEDIA_LIMIT).then_some(path);
        }
    }
    None
}

fn content_type(path: &Path) -> &'static str {
    let extension = path.extension().and_then(|extension| extension.to_str());
    match extension.map(str::to_ascii_lowercase).as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("mp4") => "video/mp4",
        Some("mov") => "video/quicktime",
        Some("webm") => "video/webm",
        Some("pdf") => "application/pdf",
        Some("md") => "text/markdown; charset=utf-8",
        Some("txt" | "log" | "diff" | "patch" | "csv") => "text/plain; charset=utf-8",
        Some("json") => "application/json",
        _ => "application/octet-stream",
    }
}
