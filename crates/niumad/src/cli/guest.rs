//! `niumad guest`: tokens for tools of others, which reach the team over the
//! Worker's `/mcp`.

use anyhow::Result;
use jiff::{Timestamp, tz::TimeZone};
use niuma_hub::{Guest, NewGuest};

use super::{GuestCommand, joined, with_session};
use crate::home::Home;

pub(super) async fn command(command: GuestCommand) -> Result<()> {
    let local = joined(&Home::open()?)?;
    let url = format!("{}/mcp", local.hub.trim_end_matches('/'));
    with_session(&local, async |client| {
        match command {
            GuestCommand::Add {
                name,
                allow,
                projects,
                days,
            } => {
                let added = client
                    .add_guest(&NewGuest {
                        name,
                        scopes: allow,
                        projects,
                        days,
                    })
                    .await?;
                println!("{}", line(&added.guest));
                println!();
                println!("地址：{url}");
                println!("token（只显示这一次）：{}", added.token);
                println!();
                println!("例如在 Claude Code 里：");
                println!(
                    "  claude mcp add --transport http niuma {url} --header \"Authorization: Bearer {}\"",
                    added.token
                );
            }
            GuestCommand::List => {
                let guests = client.guests().await?;
                if guests.is_empty() {
                    println!("还没有外部 agent。用 niumad guest add <名字> 添加。");
                }
                for guest in &guests {
                    println!("{}", line(guest));
                }
            }
            GuestCommand::Remove { name } => {
                client.remove_guest(&name).await?;
                println!("{name} 的 token 已失效。");
            }
        }
        Ok(())
    })
    .await
}

fn line(guest: &Guest) -> String {
    let day = |millis: Option<i64>, none: &str| {
        millis
            .and_then(|millis| Timestamp::from_millisecond(millis).ok())
            .map_or_else(
                || none.to_owned(),
                |at| {
                    at.to_zoned_datetime(TimeZone::system())
                        .strftime("%Y-%m-%d")
                        .to_string()
                },
            )
    };
    let projects = if guest.projects.is_empty() {
        "全部项目".to_owned()
    } else {
        guest.projects.join("、")
    };
    format!(
        "{}  权限 {}  {projects}  到期 {}  最近使用 {}",
        guest.name,
        guest.scopes.join(","),
        day(guest.expires, "不过期"),
        day(guest.seen, "从未")
    )
}
