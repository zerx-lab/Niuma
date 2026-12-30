//! Installing a runtime's npm adapter into its own folder on first use. Ported
//! from Tern's `lib/acp/src/install.rs`.
//!
//! The folder holds the adapter's `node_modules` and `installed.json`, which is
//! written last: without it the install did not finish and is done again.

use std::{
    fs::{self, File, TryLockError},
    io,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use tokio::process::Command;

use crate::catalog::{self, LaunchError};

#[derive(PartialEq, Eq, Serialize, Deserialize)]
struct Installed {
    package: String,
    version: String,
}

/// How many lines of the installer's output an error keeps.
const TAIL: usize = 20;
/// How often a caller looks whether the install it waits for is over.
const LOCK_POLL: Duration = Duration::from_millis(100);

/// The adapter's command `bin` in `folder`, once `package` at `version` is
/// there: when it is not, `install` is run to put it into the folder.
pub(crate) async fn ensure<F, Fut>(
    folder: &Path,
    package: &str,
    version: &str,
    bin: &str,
    install: F,
) -> Result<PathBuf, LaunchError>
where
    F: FnOnce(PathBuf) -> Fut,
    Fut: Future<Output = Result<(), LaunchError>>,
{
    // Held until this returns, by one caller at a time, in any process.
    let _lock = lock(folder).await?;
    let script = folder.join("node_modules").join(".bin").join(bin);
    let record = folder.join("installed.json");
    let wanted = Installed {
        package: package.to_owned(),
        version: version.to_owned(),
    };
    let found = fs::read(&record)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Installed>(&bytes).ok());
    if found.as_ref() == Some(&wanted) && script.is_file() {
        return Ok(script);
    }
    // Another version, or an install that stopped half way: start over.
    for file in ["installed.json", "package-lock.json", "bun.lock"] {
        ignore_missing(fs::remove_file(folder.join(file)))?;
    }
    ignore_missing(tokio::fs::remove_dir_all(folder.join("node_modules")).await)?;
    // Without a manifest of its own, npm and bun may install into the project of
    // a folder above.
    fs::write(folder.join("package.json"), r#"{"private":true}"#)?;
    install(folder.to_path_buf()).await?;
    if !script.is_file() {
        return Err(LaunchError::NoBin {
            package: package.to_owned(),
            bin: bin.to_owned(),
        });
    }
    let partial = folder.join("installed.json.tmp");
    fs::write(
        &partial,
        serde_json::to_vec(&wanted).map_err(io::Error::from)?,
    )?;
    fs::rename(&partial, &record)?;
    Ok(script)
}

async fn lock(folder: &Path) -> io::Result<File> {
    fs::create_dir_all(folder)?;
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(folder.join(".lock"))?;
    // Not `File::lock`: nothing can cancel it, so a caller that gave up would
    // still keep the program from ending.
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) => tokio::time::sleep(LOCK_POLL).await,
            Err(TryLockError::Error(error)) => return Err(error),
        }
    }
}

fn ignore_missing(removed: io::Result<()>) -> io::Result<()> {
    match removed {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Installs the npm package `spec` into `folder` with npm when Node.js is there
/// too, else with bun, both looked for in `search`.
pub(crate) async fn package_manager(
    folder: &Path,
    spec: &str,
    search: &[PathBuf],
) -> Result<(), LaunchError> {
    let find = |program: &str| catalog::locate_in(program, search);
    let npm = find("npm").filter(|_| find("node").is_some());
    let mut command = if let Some(npm) = npm {
        let mut command = Command::new(npm);
        command
            .args(["install", "--save-exact", "--no-audit", "--no-fund"])
            .args(["--loglevel=error", "--prefix"]);
        command
    } else if let Some(bun) = find("bun") {
        let mut command = Command::new(bun);
        command.args(["add", "--exact", "--cwd"]);
        command
    } else {
        return Err(LaunchError::NoRunner {
            package: spec.to_owned(),
        });
    };
    tracing::info!(package = spec, "installing a runtime adapter");
    let output = command
        .arg(folder)
        .arg(spec)
        .current_dir(folder)
        // npm is itself a script that looks `node` up.
        .env("PATH", catalog::join_path(search))
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await?;
    if output.status.success() {
        return Ok(());
    }
    let printed = [output.stdout, output.stderr].concat();
    let printed = String::from_utf8_lossy(&printed);
    let lines: Vec<&str> = printed.lines().collect();
    let tail = lines[lines.len().saturating_sub(TAIL)..].join("\n");
    Err(LaunchError::Install {
        package: spec.to_owned(),
        output: format!("{}\n{tail}", output.status),
    })
}

#[cfg(test)]
pub(crate) mod testing {
    use std::{
        fs,
        path::{Path, PathBuf},
        sync::atomic::{AtomicU32, Ordering},
    };

    /// A temporary folder of one test, removed with it.
    pub(crate) struct Folder(PathBuf);

    impl Folder {
        pub(crate) fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let path = std::env::temp_dir().join(format!(
                "niuma-acp-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        pub(crate) fn path(&self) -> &Path {
            &self.0
        }

        pub(crate) fn write(&self, name: &str, text: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
            path
        }

        /// A file that cannot be executed.
        pub(crate) fn file(&self, name: &str) -> PathBuf {
            self.write(name, "")
        }

        /// A file that can.
        pub(crate) fn program(&self, name: &str) -> PathBuf {
            let path = self.write(name, "#!/bin/sh\n");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            }
            path
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{
            atomic::{AtomicU32, Ordering},
            mpsc,
        },
        thread,
    };

    use super::{testing::Folder, *};

    /// An installer that counts its runs and leaves the adapter's command.
    async fn installs(
        root: &Folder,
        version: &str,
        runs: &AtomicU32,
    ) -> Result<PathBuf, LaunchError> {
        ensure(
            &root.path().join("adapter"),
            "@scope/adapter",
            version,
            "adapter",
            |_| async {
                runs.fetch_add(1, Ordering::SeqCst);
                // Long enough for a second caller to arrive meanwhile.
                tokio::time::sleep(Duration::from_millis(20)).await;
                root.program("adapter/node_modules/.bin/adapter");
                Ok(())
            },
        )
        .await
    }

    #[tokio::test]
    async fn callers_at_once_install_once_and_a_new_version_installs_again() {
        let root = Folder::new();
        let runs = AtomicU32::new(0);
        let (first, second) = tokio::join!(
            installs(&root, "1.0.0", &runs),
            installs(&root, "1.0.0", &runs)
        );
        assert_eq!(first.unwrap(), second.unwrap());
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        installs(&root, "1.0.0", &runs).await.unwrap();
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        installs(&root, "1.1.0", &runs).await.unwrap();
        assert_eq!(runs.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_caller_that_gives_up_waiting_does_not_keep_the_program_from_ending() {
        let root = Folder::new();
        fs::create_dir_all(root.path().join("adapter")).unwrap();
        let other = File::create(root.path().join("adapter/.lock")).unwrap();
        other.lock().unwrap();
        let (ended, end) = mpsc::channel();
        thread::spawn(move || {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let runs = AtomicU32::new(0);
            let waited = runtime.block_on(async {
                let install = installs(&root, "1.0.0", &runs);
                tokio::time::timeout(Duration::from_millis(50), install).await
            });
            drop(runtime);
            ended.send((waited.is_err(), runs.into_inner())).unwrap();
        });
        assert_eq!(end.recv_timeout(Duration::from_secs(10)), Ok((true, 0)));
    }

    #[tokio::test]
    async fn a_half_finished_install_is_done_again() {
        let root = Folder::new();
        let folder = root.path().join("adapter");
        let failed = ensure(&folder, "@scope/adapter", "1.0.0", "adapter", |_| async {
            root.program("adapter/node_modules/.bin/adapter");
            root.file("adapter/node_modules/left-over");
            Err(LaunchError::Install {
                package: "@scope/adapter@1.0.0".to_owned(),
                output: "interrupted".to_owned(),
            })
        })
        .await;
        assert!(matches!(failed, Err(LaunchError::Install { .. })));
        assert!(!folder.join("installed.json").exists());

        let runs = AtomicU32::new(0);
        installs(&root, "1.0.0", &runs).await.unwrap();
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        assert!(!folder.join("node_modules/left-over").exists());

        // The record alone is not enough when the command is gone.
        fs::remove_file(folder.join("node_modules/.bin/adapter")).unwrap();
        installs(&root, "1.0.0", &runs).await.unwrap();
        assert_eq!(runs.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn an_install_without_the_command_is_not_recorded() {
        let root = Folder::new();
        let folder = root.path().join("adapter");
        let result = ensure(&folder, "@scope/adapter", "1.0.0", "adapter", |_| async {
            Ok(())
        })
        .await;
        assert!(matches!(result, Err(LaunchError::NoBin { .. })));
        assert!(!folder.join("installed.json").exists());
    }
}
