//! `niumad service`: the daemon started at sign-in, by launchd on macOS, a
//! systemd user unit on Linux and a scheduled task on Windows.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
    time::Duration,
};

use anyhow::{Context as _, Result, bail, ensure};
use niuma_acp::catalog;

use super::{ServiceCommand, daemon};
use crate::home::Home;

const LABEL: &str = "dev.niuma.niumad";
/// The name of the systemd unit and of the Windows task.
const NAME: &str = "niumad";

/// What a service file says.
struct Unit<'a> {
    exe: &'a str,
    /// `$NIUMA_HOME` when it is set.
    niuma_home: Option<&'a str>,
    path: &'a str,
    /// Where launchd puts what the daemon prints.
    log: &'a str,
    /// `DOMAIN\name`, for the Windows task.
    user: &'a str,
}

#[derive(Clone, Copy)]
enum Manager {
    Launchd,
    Systemd,
    Tasks,
}

fn manager() -> Result<Manager> {
    if cfg!(target_os = "macos") {
        Ok(Manager::Launchd)
    } else if cfg!(target_os = "linux") {
        Ok(Manager::Systemd)
    } else if cfg!(windows) {
        Ok(Manager::Tasks)
    } else {
        bail!("这个系统上装不了服务，请用 niumad run")
    }
}

pub(super) fn command(home: &Home, command: ServiceCommand) -> Result<ExitCode> {
    match command {
        ServiceCommand::Install => install(home)?,
        ServiceCommand::Uninstall => uninstall(home)?,
        ServiceCommand::Start => start(home)?,
        ServiceCommand::Stop => stop(home)?,
        ServiceCommand::Status => return status(home),
    }
    Ok(ExitCode::SUCCESS)
}

/// Writes the service file and starts the daemon.
pub(super) fn install(home: &Home) -> Result<()> {
    let manager = manager()?;
    let exe = std::env::current_exe().context("找不到 niumad 自己的路径")?;
    let niuma_home = std::env::var_os("NIUMA_HOME")
        .filter(|value| !value.is_empty())
        .map(std::path::absolute)
        .transpose()?;
    let user = match std::env::var("USERDOMAIN") {
        Ok(domain) => format!(
            "{domain}\\{}",
            std::env::var("USERNAME").unwrap_or_default()
        ),
        Err(_) => std::env::var("USERNAME").unwrap_or_default(),
    };
    let path = catalog::service_path();
    let log = home.path("logs/service.log");
    let unit = Unit {
        exe: utf8(&exe)?,
        niuma_home: niuma_home.as_deref().map(utf8).transpose()?,
        path: path.to_str().context("PATH 里有不是 UTF-8 的目录")?,
        log: utf8(&log)?,
        user: &user,
    };
    let file = unit_file(home, manager)?;
    match manager {
        Manager::Launchd => {
            write(&file, launchd_plist(&unit).as_bytes())?;
            // An older one has to go first.
            quiet("launchctl", &["bootout", &launchd_target()]);
            bootstrap(&file)?;
        }
        Manager::Systemd => {
            write(&file, systemd_unit(&unit).as_bytes())?;
            call("systemctl", &["--user", "daemon-reload"])?;
            call("systemctl", &["--user", "enable", NAME])?;
            call("systemctl", &["--user", "restart", NAME])?;
            // Without linger the daemon stops when the owner logs out.
            if !quiet("loginctl", &["enable-linger"]) {
                println!(
                    "开不了 linger，退出登录后服务会停；运行 sudo loginctl enable-linger $USER"
                );
            }
        }
        Manager::Tasks => {
            // Task Scheduler reads UTF-16.
            let xml: Vec<u8> = std::iter::once(0xFEFF)
                .chain(windows_task(&unit).encode_utf16())
                .flat_map(u16::to_le_bytes)
                .collect();
            write(&file, &xml)?;
            call(
                "schtasks",
                &["/Create", "/TN", NAME, "/XML", utf8(&file)?, "/F"],
            )?;
            call("schtasks", &["/Run", "/TN", NAME])?;
        }
    }
    println!("服务已安装并启动。");
    Ok(())
}

fn uninstall(home: &Home) -> Result<()> {
    let manager = manager()?;
    let file = unit_file(home, manager)?;
    match manager {
        Manager::Launchd => {
            quiet("launchctl", &["bootout", &launchd_target()]);
            remove(&file)?;
        }
        Manager::Systemd => {
            quiet("systemctl", &["--user", "disable", "--now", NAME]);
            remove(&file)?;
            call("systemctl", &["--user", "daemon-reload"])?;
        }
        Manager::Tasks => {
            if installed(home, manager)? {
                quiet("schtasks", &["/End", "/TN", NAME]);
                call("schtasks", &["/Delete", "/TN", NAME, "/F"])?;
            }
            remove(&file)?;
        }
    }
    println!("服务已删除。");
    Ok(())
}

fn start(home: &Home) -> Result<()> {
    let manager = manager()?;
    ensure!(
        installed(home, manager)?,
        "还没安装服务：niumad service install"
    );
    match manager {
        Manager::Launchd => {
            if quiet("launchctl", &["print", &launchd_target()]) {
                call("launchctl", &["kickstart", &launchd_target()])?;
            } else {
                bootstrap(&unit_file(home, manager)?)?;
            }
        }
        Manager::Systemd => call("systemctl", &["--user", "start", NAME])?,
        Manager::Tasks => call("schtasks", &["/Run", "/TN", NAME])?,
    }
    println!("服务已启动。");
    Ok(())
}

fn stop(home: &Home) -> Result<()> {
    let manager = manager()?;
    ensure!(
        installed(home, manager)?,
        "还没安装服务：niumad service install"
    );
    match manager {
        // Unloaded, or launchd would start it again.
        Manager::Launchd => {
            if quiet("launchctl", &["print", &launchd_target()]) {
                call("launchctl", &["bootout", &launchd_target()])?;
            }
        }
        Manager::Systemd => call("systemctl", &["--user", "stop", NAME])?,
        Manager::Tasks => call("schtasks", &["/End", "/TN", NAME])?,
    }
    println!("服务已停止。");
    Ok(())
}

/// Exit code 0 only while a daemon runs.
fn status(home: &Home) -> Result<ExitCode> {
    let installed = installed(home, manager()?)?;
    let running = daemon::running(home)?;
    println!(
        "服务{}，niumad {}。",
        if installed {
            "已安装"
        } else {
            "没有安装"
        },
        if running { "在运行" } else { "没有运行" }
    );
    Ok(if running {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn installed(home: &Home, manager: Manager) -> Result<bool> {
    Ok(match manager {
        Manager::Tasks => quiet("schtasks", &["/Query", "/TN", NAME]),
        Manager::Launchd | Manager::Systemd => unit_file(home, manager)?.is_file(),
    })
}

fn unit_file(home: &Home, manager: Manager) -> Result<PathBuf> {
    let user = || std::env::home_dir().context("找不到用户目录");
    Ok(match manager {
        Manager::Launchd => user()?
            .join("Library/LaunchAgents")
            .join(format!("{LABEL}.plist")),
        Manager::Systemd => match std::env::var_os("XDG_CONFIG_HOME") {
            Some(config) if !config.is_empty() => PathBuf::from(config),
            _ => user()?.join(".config"),
        }
        .join("systemd/user")
        .join(format!("{NAME}.service")),
        Manager::Tasks => home.path("niumad-task.xml"),
    })
}

fn launchd_domain() -> String {
    #[cfg(unix)]
    // SAFETY: `getuid` only reads this process's user id.
    let uid = unsafe { libc::getuid() };
    #[cfg(not(unix))]
    let uid = 0;
    format!("gui/{uid}")
}

fn launchd_target() -> String {
    format!("{}/{LABEL}", launchd_domain())
}

/// Loads the job, which starts it. A `bootout` just before may still be under
/// way, so it is tried for a few seconds.
fn bootstrap(file: &Path) -> Result<()> {
    let domain = launchd_domain();
    let args = ["bootstrap", domain.as_str(), utf8(file)?];
    for _ in 0..10 {
        if quiet("launchctl", &args) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    call("launchctl", &args)
}

fn utf8(path: &Path) -> Result<&str> {
    path.to_str()
        .with_context(|| format!("路径不是 UTF-8：{}", path.display()))
}

fn write(file: &Path, bytes: &[u8]) -> Result<()> {
    let write = || -> std::io::Result<()> {
        if let Some(dir) = file.parent() {
            fs::create_dir_all(dir)?;
        }
        fs::write(file, bytes)
    };
    write().with_context(|| format!("写不了 {}", file.display()))
}

fn remove(file: &Path) -> Result<()> {
    match fs::remove_file(file) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(error).with_context(|| format!("删不掉 {}", file.display()))
        }
        _ => Ok(()),
    }
}

fn call(program: &str, args: &[&str]) -> Result<()> {
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("运行不了 {program}"))?;
    ensure!(
        output.status.success(),
        "{program} {} 失败：{}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

/// Whether the command succeeded, without showing anything.
fn quiet(program: &str, args: &[&str]) -> bool {
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn launchd_plist(unit: &Unit) -> String {
    let home = unit.niuma_home.map_or_else(String::new, |home| {
        format!(
            "\n    <key>NIUMA_HOME</key>\n    <string>{}</string>",
            xml(home)
        )
    });
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{LABEL}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{exe}</string>
    <string>run</string>
  </array>
  <key>EnvironmentVariables</key>
  <dict>
    <key>PATH</key>
    <string>{path}</string>
    <key>{under}</key>
    <string>1</string>{home}
  </dict>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
  <key>ExitTimeOut</key>
  <integer>90</integer>
  <key>StandardOutPath</key>
  <string>{log}</string>
  <key>StandardErrorPath</key>
  <string>{log}</string>
</dict>
</plist>
"#,
        exe = xml(unit.exe),
        path = xml(unit.path),
        under = daemon::UNDER_LAUNCHD,
        log = xml(unit.log),
    )
}

/// One word of a unit file: quoted, with systemd's specifiers escaped.
fn quoted(text: &str) -> String {
    let escaped = text
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%");
    format!("\"{escaped}\"")
}

fn systemd_unit(unit: &Unit) -> String {
    // `ExecStart` alone expands variables.
    let exe = quoted(&unit.exe.replace('$', "$$"));
    let path = quoted(&format!("PATH={}", unit.path));
    let home = unit.niuma_home.map_or_else(String::new, |home| {
        format!("Environment={}\n", quoted(&format!("NIUMA_HOME={home}")))
    });
    format!(
        "[Unit]
Description=Niuma daemon
After=network-online.target

[Service]
ExecStart={exe} run
Environment={path}
{home}Restart=always
RestartSec=10
# The daemon ends its agents itself, after their tasks are back in the queue.
KillMode=mixed
TimeoutStopSec=90
# At the memory limit one build is killed, not the daemon with all its runs.
OOMPolicy=continue

[Install]
WantedBy=default.target
"
    )
}

fn windows_task(unit: &Unit) -> String {
    let exe = xml(unit.exe);
    let user = xml(unit.user);
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <Triggers>
    <LogonTrigger>
      <UserId>{user}</UserId>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{user}</UserId>
      <LogonType>InteractiveToken</LogonType>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <RestartOnFailure>
      <Interval>PT1M</Interval>
      <Count>999</Count>
    </RestartOnFailure>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{exe}</Command>
      <Arguments>run</Arguments>
    </Exec>
  </Actions>
</Task>
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_with_spaces_stays_one_path() {
        let unit = Unit {
            exe: "/Users/a b/R&D $1/niumad",
            niuma_home: Some("/Users/a b/niuma 100%"),
            path: "/usr/bin:/Users/a b/bin",
            log: "/Users/a b/niuma 100%/logs/service.log",
            user: "PC\\a b",
        };
        let plist = launchd_plist(&unit);
        assert!(
            plist.contains(
                "<string>/Users/a b/R&amp;D $1/niumad</string>\n    <string>run</string>"
            )
        );
        assert!(
            plist.contains("<key>NIUMA_HOME</key>\n    <string>/Users/a b/niuma 100%</string>")
        );
        let systemd = systemd_unit(&unit);
        assert!(systemd.contains("\nExecStart=\"/Users/a b/R&D $$1/niumad\" run\n"));
        assert!(systemd.contains("\nEnvironment=\"PATH=/usr/bin:/Users/a b/bin\"\n"));
        assert!(systemd.contains("\nEnvironment=\"NIUMA_HOME=/Users/a b/niuma 100%%\"\n"));
        let task = windows_task(&Unit {
            exe: r"C:\Program Files\niuma\niumad.exe",
            ..unit
        });
        assert!(task.contains(
            "<Command>C:\\Program Files\\niuma\\niumad.exe</Command>\n      <Arguments>run</Arguments>"
        ));
    }
}
