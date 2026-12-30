//! This machine's folder, `~/.niuma` (`$NIUMA_HOME`), and `niuma.toml` in it.

use std::{
    fs::{self, DirBuilder, OpenOptions},
    io::{self, ErrorKind, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

/// Where `niumad` is installed. An update replaces the file while the daemon
/// runs; the path then leads to the new one.
pub(crate) fn niumad_path() -> Result<PathBuf> {
    std::env::current_exe()
        .map(replaced)
        .context("cannot tell where niumad is")
}

/// Linux marks the path of a program whose file is gone.
fn replaced(exe: PathBuf) -> PathBuf {
    match exe.to_str().and_then(|exe| exe.strip_suffix(" (deleted)")) {
        Some(path) if !exe.exists() => PathBuf::from(path),
        _ => exe,
    }
}

const FOLDERS: [&str; 5] = ["data", "work", "sessions", "logs", "accounts"];
const CONFIG: &str = "niuma.toml";

#[derive(Clone, Debug)]
pub struct Home {
    root: PathBuf,
}

impl Home {
    /// `$NIUMA_HOME`, else `~/.niuma`.
    pub fn open() -> Result<Self> {
        let root = match std::env::var_os("NIUMA_HOME").filter(|root| !root.is_empty()) {
            Some(root) => PathBuf::from(root),
            None => std::env::home_dir()
                .context("this account has no home directory; set NIUMA_HOME")?
                .join(".niuma"),
        };
        Self::at(root)
    }

    pub fn at(root: PathBuf) -> Result<Self> {
        let mut builder = DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        for dir in std::iter::once(root.clone()).chain(FOLDERS.map(|name| root.join(name))) {
            builder
                .create(&dir)
                .with_context(|| format!("cannot create {}", dir.display()))?;
        }
        Ok(Self { root })
    }

    pub fn path(&self, relative: &str) -> PathBuf {
        self.root.join(relative)
    }
}

/// What only this machine knows: where the Worker is and who the machine is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Local {
    pub hub: String,
    pub token: String,
    pub host: String,
    #[serde(default)]
    pub primary: bool,
    /// The letter in this machine's task ids; the primary has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<char>,
    #[serde(default)]
    pub caps: Vec<String>,
}

impl Local {
    /// None before the machine has joined.
    pub fn load(home: &Home) -> Result<Option<Self>> {
        let path = home.path(CONFIG);
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error).with_context(|| format!("cannot read {}", path.display()));
            }
        };
        toml::from_str(&text)
            .map(Some)
            .with_context(|| format!("cannot read {}", path.display()))
    }

    pub fn save(&self, home: &Home) -> Result<()> {
        let path = home.path(CONFIG);
        write_atomic(&path, toml::to_string(self)?.as_bytes())
            .with_context(|| format!("cannot write {}", path.display()))
    }
}

/// Writes through a hidden temporary file, so a reader sees the old content or
/// the new one. The file is only this user's (0600).
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(ErrorKind::InvalidInput.into());
    };
    fs::create_dir_all(dir)?;
    let name = name.to_string_lossy();
    let temporary = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&temporary)?;
    // Synced before the rename, or a power cut can leave the new name empty.
    let written = file
        .write_all(bytes)
        .and_then(|()| file.sync_all())
        .and_then(|()| fs::rename(&temporary, path));
    if written.is_err() {
        // The write's own error is the one to report.
        let _ = fs::remove_file(&temporary);
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_updated_program_is_found_at_its_old_path() {
        let program = PathBuf::from("/nowhere/bin/niumad");
        assert_eq!(replaced("/nowhere/bin/niumad (deleted)".into()), program);
        assert_eq!(replaced(program.clone()), program);
    }
}
