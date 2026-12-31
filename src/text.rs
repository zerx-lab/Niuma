//! Every word of the interface, in Chinese and English.
//!
//! The language belongs to one app, not to the process: the UI thread holds it
//! and the threads that work for it [`join`] it, so tests do not share one.

use std::{
    borrow::Borrow,
    cell::RefCell,
    fmt,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use niuma_core::Language;
use stencil_i18n::Locale;

/// The language of one app; true is English.
#[derive(Clone, Default)]
pub struct Shared(Arc<AtomicBool>);

thread_local! {
    static SHARED: RefCell<Shared> = RefCell::default();
}

/// The language of this thread's app, for another thread to [`join`].
pub fn shared() -> Shared {
    SHARED.with_borrow(Clone::clone)
}

/// Makes this thread speak the language of the app `shared` came from.
pub fn join(shared: Shared) {
    SHARED.set(shared);
}

pub fn language() -> Language {
    if SHARED.with_borrow(|shared| shared.0.load(Ordering::Relaxed)) {
        Language::En
    } else {
        Language::Zh
    }
}

pub fn set_language(language: Language) {
    SHARED.with_borrow(|shared| {
        shared.0.store(language == Language::En, Ordering::Relaxed);
    });
    // The words of the framework's own parts, such as a button's "Copied".
    stencil_i18n::set_locale(locale());
}

/// The language of this thread's app, for the framework.
pub fn locale() -> Locale {
    match language() {
        Language::Zh => Locale::parse("zh-Hans").expect("a language tag"),
        Language::En => Locale::EN,
    }
}

/// `format!` in the language of this thread's app.
macro_rules! say {
    ($zh:literal, $en:literal $(, $arg:expr)* $(,)?) => {
        match language() {
            Language::Zh => format!($zh $(, $arg)*),
            Language::En => format!($en $(, $arg)*),
        }
    };
}

/// The English plural ending.
fn plural<T: PartialEq + From<u8>>(count: T) -> &'static str {
    if count == T::from(1) { "" } else { "s" }
}

fn month_name(month: i8) -> &'static str {
    [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ][usize::from(month.unsigned_abs() + 11) % 12]
}

/// Items on one line.
pub fn list<S: Borrow<str>>(items: &[S]) -> String {
    items.join(match language() {
        Language::Zh => "、",
        Language::En => ", ",
    })
}

/// What something is about, then what is said about it.
pub fn labeled(label: &str, detail: impl fmt::Display) -> String {
    say!("{label}：{detail}", "{label}: {detail}")
}

/// Words with a remark after them.
pub fn noted(words: &str, remark: &str) -> String {
    say!("{words}（{remark}）", "{words} ({remark})")
}

/// Words in both languages. A constant can hold it; [`Text::get`] picks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Text {
    zh: &'static str,
    en: &'static str,
}

impl Text {
    /// Refuses an empty string: a `const` without both languages does not build.
    pub const fn new(zh: &'static str, en: &'static str) -> Self {
        assert!(
            !zh.is_empty() && !en.is_empty(),
            "a text has both languages"
        );
        Self { zh, en }
    }

    pub fn get(self) -> &'static str {
        match language() {
            Language::Zh => self.zh,
            Language::En => self.en,
        }
    }
}

impl fmt::Display for Text {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.get())
    }
}

pub const APP: Text = Text::new("Niuma", "Niuma");

pub const OVERVIEW: Text = Text::new("总览", "Overview");
pub const UNGROUPED: Text = Text::new("未分组", "Ungrouped");
pub const NEW_PROJECT: Text = Text::new("新建项目", "New project");
pub const AUTOMATION: Text = Text::new("自动化", "Automation");
pub const REPORTS: Text = Text::new("报告", "Reports");
pub const HOSTS: Text = Text::new("机器", "Machines");
pub const SETTINGS: Text = Text::new("设置", "Settings");
pub const LOGIN: Text = Text::new("登录", "Sign in");

pub const MORE: Text = Text::new("更多", "More");
pub const LESS: Text = Text::new("收起", "Less");
pub const FOLD: Text = Text::new("折叠", "Collapse");
pub const UNFOLD: Text = Text::new("展开", "Expand");

pub const TOGGLE_SIDEBAR: Text = Text::new("切换侧边栏（⌘B）", "Toggle sidebar (⌘B)");
pub const RESIZE_SIDEBAR: Text = Text::new("调整侧边栏宽度", "Resize the sidebar");
pub const BACK: Text = Text::new("后退（⌘[）", "Back (⌘[)");
pub const FORWARD: Text = Text::new("前进（⌘]）", "Forward (⌘])");
pub const TILE_SPLIT: Text = Text::new(
    "向右分屏（⌘D），按住 ⌥ 向下分屏（⇧⌘D）",
    "Split right (⌘D), with ⌥ split down (⇧⌘D)",
);
pub const TILE_PICK: Text = Text::new("选择内容", "Choose a page");
pub const TILE_PICK_SEARCH: Text =
    Text::new("搜索页面、项目或任务", "Search pages, projects and tasks");
pub const TILE_PICK_NONE: Text = Text::new("没有匹配的内容", "Nothing matches");
pub const TILE_SPLIT_RIGHT: Text = Text::new("向右分屏", "Split right");
pub const TILE_SPLIT_DOWN: Text = Text::new("向下分屏", "Split down");
pub const TILE_CLOSE: Text = Text::new("关闭分屏（⌘W）", "Close pane (⌘W)");
pub const TILE_CLOSE_CURRENT: Text = Text::new("关闭当前分屏", "Close this pane");
pub const TILE_NO_ROOM: Text = Text::new("放不下更多分屏", "No room for another pane");
pub const TILE_NO_ROOM_NOTE: Text = Text::new(
    "拉大窗口，或先关闭一个分屏",
    "Enlarge the window or close a pane first",
);
pub const RESIZE_TILE: Text = Text::new("调整分屏大小", "Resize the panes");

pub const REST_MENU: Text = Text::new("休息", "Rest");
pub const REST_HOUR: Text = Text::new("休息 1 小时", "Rest for 1 hour");
pub const REST_MORNING: Text = Text::new("休息到明早", "Rest until morning");
pub const RESUME: Text = Text::new("恢复工作", "Resume work");
pub const RESTING: Text = Text::new("休息中", "Resting");

pub const APPEARANCE: Text = Text::new("外观", "Appearance");
pub const THEME_SYSTEM: Text = Text::new("跟随系统", "System");
pub const THEME_LIGHT: Text = Text::new("浅色", "Light");
pub const THEME_DARK: Text = Text::new("深色", "Dark");

pub const PALETTE: Text = Text::new("跳转或执行命令", "Go to or run a command");
pub const PALETTE_PLACEHOLDER: Text =
    Text::new("搜索任务、项目和页面", "Search tasks, projects and pages");
pub const PALETTE_EMPTY: Text = Text::new("没有匹配项", "No matches");
pub const PALETTE_TASKS: Text = Text::new("任务", "Tasks");
pub const PALETTE_PROJECTS: Text = Text::new("项目", "Projects");
pub const PALETTE_PAGES: Text = Text::new("页面", "Pages");

pub const NEW_TASK: Text = Text::new("新建任务", "New task");
pub const TASK_TITLE: Text = Text::new("标题", "Title");
pub const TASK_TITLE_HINT: Text = Text::new("要团队做什么", "What should the team do?");
pub const TASK_DETAILS: Text = Text::new("详情", "Details");
pub const TASK_DETAILS_HINT: Text = Text::new(
    "背景、要求、验收标准",
    "Background, requirements, acceptance criteria",
);
pub const PROJECT: Text = Text::new("项目", "Project");
pub const PRIORITY: Text = Text::new("优先级", "Priority");
pub const URGENT: Text = Text::new("紧急", "Urgent");
pub const HIGH: Text = Text::new("高", "High");
pub const NORMAL: Text = Text::new("普通", "Normal");
pub const LOW: Text = Text::new("低", "Low");
pub const CREATE: Text = Text::new("创建", "Create");
pub const CANCEL: Text = Text::new("取消", "Cancel");
pub const TITLE_MISSING: Text = Text::new("写个标题", "Enter a title");

pub const PROJECT_NAME: Text = Text::new("名称", "Name");
pub const PROJECT_SLUG: Text = Text::new("标识", "ID");
pub const PROJECT_SLUG_HINT: Text =
    Text::new("小写字母、数字和 -", "Lowercase letters, digits and -");
pub const PROJECT_REPO: Text = Text::new("仓库", "Repository");
pub const PROJECT_REPO_HINT: Text = Text::new("owner/name，可不填", "owner/name, optional");
pub const NAME_MISSING: Text = Text::new("写个名称", "Enter a name");
pub const SLUG_INVALID: Text = Text::new(
    "标识只能用小写字母、数字和 -，最多 40 个字符",
    "Use up to 40 lowercase letters, digits and -",
);
pub const SLUG_TAKEN: Text = Text::new("这个标识已经被用了", "This ID is already taken");
pub const REPO_INVALID: Text = Text::new(
    "仓库要写成 owner/name",
    "Write the repository as owner/name",
);

pub const PREFS_UNREADABLE: Text = Text::new(
    "读不了本地界面设置",
    "Couldn't read the local interface settings",
);
pub const PREFS_UNSAVED: Text = Text::new("界面设置没保存", "Interface settings not saved");
pub const FAILED: Text = Text::new("操作失败", "Something went wrong");

pub const NOTHING_WAITING: Text = Text::new("没有需要你处理的事", "Nothing is waiting for you");
pub const NO_TASKS: Text = Text::new("还没有任务", "No tasks yet");
pub const NO_TASKS_HINT: Text = Text::new(
    "按 ⌘N 交给团队一件事",
    "Press ⌘N to give the team something to do",
);
pub const PROJECT_GONE: Text = Text::new("项目不存在", "Project not found");
pub const PROJECT_GONE_HINT: Text = Text::new(
    "它可能已被删除或归档",
    "It may have been deleted or archived",
);
pub const TASK_MISSING: Text = Text::new("找不到这个任务", "Task not found");
pub const TASK_RUNNING: Text = Text::new("正在运行", "Running");
pub const TASK_WAITING_ANSWER: Text = Text::new("在等你的回复", "Waiting for your reply");
pub const TASK_WAITING_APPROVAL: Text = Text::new("你批准后开始", "Starts once you approve");
pub const TASK_STARTS_SOON: Text = Text::new("轮到它时自动开始", "Starts when its turn comes");

// 自动化和报告页
pub const AUTO_ROUTINES: Text = Text::new("例行任务", "Routines");
pub const AUTO_GITHUB: Text = Text::new("GitHub", "GitHub");
pub const AUTO_HOOKS: Text = Text::new("Webhook", "Webhooks");
pub const AUTO_DELIVERIES: Text = Text::new("投递记录", "Deliveries");
pub const AUTO_SAVE: Text = Text::new("保存", "Save");
pub const AUTO_DELETE: Text = Text::new("删除", "Delete");
pub const AUTO_COPY_URL: Text = Text::new("复制地址", "Copy URL");
pub const AUTO_COPY_TOKEN: Text = Text::new("复制 token", "Copy token");
pub const AUTO_COPY_SECRET: Text = Text::new("复制密钥", "Copy secret");
pub const AUTO_COPY_COMMAND: Text = Text::new("复制命令", "Copy command");
pub const AUTO_COPY_EXAMPLE: Text = Text::new("复制示例", "Copy example");
pub const AUTO_COPIED: Text = Text::new("已复制", "Copied");

pub const ROUTINE_NEW: Text = Text::new("新建例行任务", "New routine");
pub const ROUTINE_EDIT: Text = Text::new("编辑例行任务", "Edit routine");
pub const ROUTINE_NONE: Text = Text::new("还没有例行任务", "No routines yet");
pub const ROUTINE_NONE_HINT: Text = Text::new(
    "按固定周期自动开任务，比如每天早上巡检 CI",
    "Open tasks on a schedule, such as checking CI every morning",
);
pub const ROUTINE_NAME: Text = Text::new("名称", "Name");
pub const ROUTINE_PROMPT: Text = Text::new("指令", "Instructions");
pub const ROUTINE_PROMPT_HINT: Text = Text::new("每次运行要做什么", "What each run should do");
pub const ROUTINE_PROMPT_MISSING: Text = Text::new("写清要做什么", "Say what to do");
pub const ROUTINE_NAME_TAKEN: Text = Text::new("这个名称已经被用了", "This name is already taken");
pub const ROUTINE_MEMBER: Text = Text::new("成员", "Member");
pub const ROUTINE_SCHEDULE: Text = Text::new("周期", "Schedule");
pub const ROUTINE_DAILY: Text = Text::new("每天", "Daily");
pub const ROUTINE_WEEKDAYS: Text = Text::new("工作日", "Weekdays");
pub const ROUTINE_WEEKLY: Text = Text::new("每周", "Weekly");
pub const ROUTINE_INTERVAL: Text = Text::new("间隔", "Interval");
pub const ROUTINE_CUSTOM: Text = Text::new("自定义", "Custom");
pub const ROUTINE_TIME: Text = Text::new("时间", "Time");
pub const ROUTINE_TIME_INVALID: Text = Text::new(
    "时间写成 HH:MM，比如 09:00",
    "Enter the time as HH:MM, e.g. 09:00",
);
pub const ROUTINE_WEEKDAY: Text = Text::new("星期", "Day");
pub const ROUTINE_HOURS: Text = Text::new("每几小时", "Hours between runs");
pub const ROUTINE_HOURS_INVALID: Text = Text::new("填一个正整数", "Enter a whole number above 0");
pub const ROUTINE_EXPRESSION: Text = Text::new("周期写法", "Expression");
pub const ROUTINE_EXPRESSION_HINT: Text = Text::new(
    "比如 15m、90m、hourly、daily 09:00",
    "e.g. 15m, 90m, hourly, daily 09:00",
);
pub const ROUTINE_NEXT: Text = Text::new("接下来", "Next runs");
pub const ROUTINE_REST: Text = Text::new("休息时间", "rest hours");
pub const ROUTINE_REST_NOTE: Text = Text::new(
    "休息时间内不运行，结束后补跑一次",
    "Doesn't run during rest hours; runs once when they end",
);
pub const ROUTINE_RUN: Text = Text::new("立即运行", "Run now");
pub const ROUTINE_OFF: Text = Text::new("已停用", "Disabled");
pub const ROUTINE_DUE: Text = Text::new("马上运行", "Runs shortly");
pub const ROUTINE_BAD: Text =
    Text::new("周期看不懂，不会运行", "Unreadable schedule; it won't run");
pub const ROUTINE_NEVER: Text = Text::new("没有运行记录", "No runs yet");
pub const ROUTINE_DELETE_BODY: Text = Text::new(
    "之后不再定时运行，已经开的任务不受影响",
    "It stops running on schedule. Tasks already opened are not affected",
);

pub const GITHUB_STATE: Text = Text::new("状态", "Status");
pub const GITHUB_CONFIGURED: Text = Text::new("已配置", "Configured");
pub const GITHUB_UNCONFIGURED: Text = Text::new("还没有密钥", "No secret yet");
pub const GITHUB_URL: Text = Text::new("Webhook 地址", "Webhook URL");
pub const GITHUB_SECRET: Text = Text::new("密钥", "Secret");
pub const GITHUB_NEW_SECRET: Text = Text::new("生成新密钥", "New secret");
pub const GITHUB_NEW_SECRET_TITLE: Text =
    Text::new("生成新的 GitHub 密钥？", "Create a new GitHub secret?");
pub const GITHUB_NEW_SECRET_BODY: Text = Text::new(
    "旧密钥立即失效，用它的仓库要重新运行 niumad webhook setup",
    "The old secret stops working at once. Repositories using it need niumad webhook setup again",
);
pub const GITHUB_SECRET_ONCE: Text = Text::new(
    "只显示这一次。之前的密钥已经失效，仓库要重新接入",
    "Shown only once. The old secret no longer works, so set the repositories up again",
);
pub const GITHUB_SETUP: Text = Text::new("接入仓库", "Connect a repository");
pub const GITHUB_SETUP_HINT: Text = Text::new(
    "在登录了 gh 的机器上运行",
    "Run on a machine where gh is signed in",
);
pub const GITHUB_SETUP_COMMAND: Text = Text::new(
    "niumad webhook setup owner/repo",
    "niumad webhook setup owner/repo",
);
pub const GITHUB_REPOS: Text = Text::new("接收事件的仓库", "Repositories sending events");
pub const GITHUB_NO_REPOS: Text = Text::new(
    "还没有项目关联仓库，到项目设置里添加",
    "No project has a repository yet; add one in project settings",
);
pub const GITHUB_OFF: Text = Text::new("不接收事件", "Not receiving events");
pub const GITHUB_PROJECT_SETTINGS: Text = Text::new("项目设置", "Project settings");

pub const HOOK_NEW: Text = Text::new("新建 webhook", "New webhook");
pub const HOOK_EDIT: Text = Text::new("编辑 webhook", "Edit webhook");
pub const HOOK_NONE: Text = Text::new("还没有 webhook", "No webhooks yet");
pub const HOOK_NONE_HINT: Text = Text::new(
    "监控、CI 等能发 HTTP 请求的服务都可以用它开任务",
    "Monitoring, CI and anything else that sends HTTP requests can open tasks with one",
);
pub const HOOK_NAME: Text = Text::new("名称", "Name");
pub const HOOK_ID: Text = Text::new("标识", "ID");
pub const HOOK_ID_HINT: Text = Text::new(
    "小写字母、数字和 -，会出现在地址里",
    "Lowercase letters, digits and -; part of the URL",
);
pub const HOOK_ID_RESERVED: Text = Text::new(
    "github 和 forgejo 是保留标识",
    "github and forgejo are reserved",
);
pub const HOOK_MEMBER_DEFAULT: Text = Text::new("默认", "Default");
pub const HOOK_INSTRUCTIONS: Text = Text::new("指令", "Instructions");
pub const HOOK_INSTRUCTIONS_HINT: Text = Text::new(
    "收到请求后怎么处理，请求内容会附在任务里",
    "How to handle a request; its body is attached to the task",
);
pub const HOOK_URL: Text = Text::new("地址", "URL");
pub const HOOK_TOKEN: Text = Text::new("token", "token");
pub const HOOK_EXAMPLE: Text = Text::new("示例", "Example");
pub const HOOK_DISMISS: Text = Text::new("记下了", "Got it");
pub const HOOK_EXAMPLE_BODY: Text = Text::new(
    r#"{"title":"磁盘快满了"}"#,
    r#"{"title":"Disk almost full"}"#,
);

pub const DELIVERY_ALL: Text = Text::new("全部", "All");
pub const DELIVERY_FAILED: Text = Text::new("失败", "Failed");
pub const DELIVERY_SKIPPED: Text = Text::new("跳过", "Skipped");
pub const DELIVERY_DONE: Text = Text::new("已处理", "Processed");
pub const DELIVERY_WAS_SKIPPED: Text = Text::new("已跳过", "Skipped");
pub const DELIVERY_REPLAYING: Text =
    Text::new("重放中，等主机处理", "Replaying, waiting for the primary");
pub const DELIVERY_REPLAY: Text = Text::new("重放", "Replay");
pub const DELIVERY_MORE: Text = Text::new("加载更早的记录", "Load earlier deliveries");
pub const DELIVERY_REQUEST: Text = Text::new("请求", "Request");
pub const DELIVERY_NONE: Text = Text::new("还没有投递记录", "No deliveries yet");
pub const DELIVERY_NONE_HINT: Text = Text::new(
    "GitHub 和 webhook 发来的请求会列在这里",
    "Requests from GitHub and webhooks are listed here",
);
pub const DELIVERY_NONE_FAILED: Text = Text::new("没有失败的投递", "No failed deliveries");
pub const DELIVERY_NONE_SKIPPED: Text = Text::new("没有跳过的投递", "No skipped deliveries");

pub const REPORT_SEARCH: Text = Text::new("搜索报告", "Search reports");
pub const REPORT_NONE: Text = Text::new("还没有报告", "No reports yet");
pub const REPORT_NONE_HINT: Text = Text::new(
    "在自动化里加一个例行任务，让它把报告写到 reports/<项目>/ 下",
    "Add a routine in Automation that writes reports to reports/<project>/",
);
pub const REPORT_NO_MATCH: Text = Text::new("没有匹配的报告", "No matching reports");
pub const REPORT_COPY: Text = Text::new("复制", "Copy");
pub const REPORT_TODAY: Text = Text::new("今天", "Today");
pub const REPORT_YESTERDAY: Text = Text::new("昨天", "Yesterday");

pub fn auto_enable(name: &str) -> String {
    say!("启用 {name}", "Enable {name}")
}

pub fn auto_edit(name: &str) -> String {
    say!("编辑 {name}", "Edit {name}")
}

pub fn auto_delete(name: &str) -> String {
    say!("删除 {name}", "Delete {name}")
}

pub fn routine_delete_title(name: &str) -> String {
    say!("删除例行任务「{name}」？", "Delete routine \"{name}\"?")
}

/// A day of the week, 1 for Monday.
pub fn weekday(day: usize) -> &'static str {
    let days = match language() {
        Language::Zh => ["一", "二", "三", "四", "五", "六", "日"],
        Language::En => ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"],
    };
    days[(day + 6) % 7]
}

pub fn every_unknown(written: &str) -> String {
    say!(
        "看不懂执行周期「{written}」，可以写 15m、2h、hourly、daily 09:00、weekdays 09:00 或 weekly MON 09:00",
        "Unreadable schedule \"{written}\". Try 15m, 2h, hourly, daily 09:00, weekdays 09:00 or weekly MON 09:00"
    )
}

pub fn every_too_short(written: &str) -> String {
    say!(
        "间隔「{written}」太短，至少 5m",
        "\"{written}\" is too short; the minimum is 5m"
    )
}

pub fn routine_daily(time: &str) -> String {
    say!("每天 {time}", "Daily {time}")
}

pub fn routine_weekdays(time: &str) -> String {
    say!("工作日 {time}", "Weekdays {time}")
}

pub fn routine_weekly(day: usize, time: &str) -> String {
    let day = weekday(day);
    say!("每周{day} {time}", "Every {day} {time}")
}

pub fn routine_every(seconds: i64) -> String {
    if seconds % 3600 == 0 {
        match (language(), seconds / 3600) {
            (Language::En, 1) => "Every hour".to_owned(),
            (_, hours) => say!("每 {hours} 小时", "Every {hours} hours"),
        }
    } else {
        say!("每 {} 分钟", "Every {} min", seconds / 60)
    }
}

pub fn day_today(time: &str) -> String {
    say!("今天 {time}", "today {time}")
}

pub fn day_tomorrow(time: &str) -> String {
    say!("明天 {time}", "tomorrow {time}")
}

pub fn day_of_week(day: usize, time: &str) -> String {
    let day = weekday(day);
    say!("周{day} {time}", "{day} {time}")
}

pub fn day_of_month(month: i8, day: i8, time: &str) -> String {
    let name = month_name(month);
    say!("{month}月{day}日 {time}", "{name} {day} {time}")
}

pub fn routine_next(when: &str) -> String {
    say!("下次 {when}", "Next: {when}")
}

pub fn routine_within(seconds: i64) -> String {
    if seconds % 3600 == 0 {
        let hours = seconds / 3600;
        let s = plural(hours);
        say!("{hours} 小时内运行", "Runs within {hours} hour{s}")
    } else {
        say!("{} 分钟内运行", "Runs within {} min", seconds / 60)
    }
}

pub fn routine_flow(flow: &str) -> String {
    say!(
        "流程 {flow}：脚本查找要做的事，每件开一个任务",
        "Flow {flow}: a script finds the work and opens a task for each item"
    )
}

pub fn routine_last(ago: &str) -> String {
    say!("上次 {ago}", "Ran {ago}")
}

pub fn github_copy_command(repo: &str) -> String {
    say!(
        "复制 {repo} 的接入命令",
        "Copy the setup command for {repo}"
    )
}

pub fn hook_created(name: &str) -> String {
    say!(
        "「{name}」已创建，token 只显示这一次",
        "\"{name}\" created. The token is shown only once"
    )
}

pub fn hook_delete_title(name: &str) -> String {
    say!("删除 webhook「{name}」？", "Delete webhook \"{name}\"?")
}

pub fn hook_delete_body(id: &str) -> String {
    say!(
        "地址 /hook/{id} 和它的 token 立即失效",
        "/hook/{id} and its token stop working at once"
    )
}

pub fn delivery_reason(state: &str, reason: &str) -> String {
    say!("{state}：{reason}", "{state}: {reason}")
}

pub fn report_date(month: i8, day: i8) -> String {
    let name = month_name(month);
    say!("{month}月{day}日", "{name} {day}")
}

pub fn report_year_date(year: i16, month: i8, day: i8) -> String {
    let name = month_name(month);
    say!("{year}年{month}月{day}日", "{name} {day}, {year}")
}

pub fn report_writers(names: &[&str]) -> String {
    match language() {
        Language::Zh => format!("例行任务「{}」写的报告会出现在这里", names.join("」「")),
        Language::En => {
            let s = plural(names.len());
            let names = names.join("\", \"");
            format!("Reports written by the routine{s} \"{names}\" show up here")
        }
    }
}

pub fn report_open_task(id: &str) -> String {
    say!("打开任务 {id}", "Open task {id}")
}

pub fn report_count(count: usize) -> String {
    let s = plural(count);
    say!("{count} 份报告", "{count} report{s}")
}
pub const NO_HOSTS: Text = Text::new("还没有机器", "No machines yet");
pub const NO_HOSTS_HINT: Text = Text::new(
    "在机器上运行 niumad 加入团队",
    "Run niumad on a machine to join the team",
);

pub const SECTION_GENERAL: Text = Text::new("通用", "General");
pub const SECTION_MEMBERS: Text = Text::new("成员", "Members");
pub const SECTION_MEMBERS_HINT: Text = Text::new(
    "每个成员可以用不同的 runtime、模型和自主程度；停用后不接新任务",
    "Each member can have its own runtime, model and autonomy; a disabled one takes no new tasks",
);
pub const SECTION_RUNTIMES: Text = Text::new("Runtime", "Runtimes");
pub const SECTION_RUNTIMES_HINT: Text = Text::new(
    "claude、codex、omp 等 ACP runtime 的启动方式",
    "How ACP runtimes such as claude, codex and omp start",
);
pub const SECTION_ACCOUNTS: Text = Text::new("账号", "Accounts");
pub const SECTION_ACCOUNTS_HINT: Text =
    Text::new("AI 账号和它们的优先级", "AI accounts and their priority");
pub const SECTION_REST: Text = Text::new("休息时间", "Rest hours");
pub const SECTION_REST_HINT: Text = Text::new(
    "休息时不开新任务，也不打扰你",
    "No new tasks and no interruptions while resting",
);
pub const SECTION_NOTIFY: Text = Text::new("通知", "Notifications");
pub const SECTION_NOTIFY_HINT: Text = Text::new("只对这台电脑生效", "For this computer only");
pub const SECTION_SAFETY: Text = Text::new("安全", "Safety");
pub const SECTION_SAFETY_HINT: Text = Text::new(
    "agent 执行命令时的限制",
    "Limits on the commands agents run",
);

// 登录、连接、通知和窗口框架
pub const LOGIN_TITLE: Text = Text::new("登录到你的 hub", "Sign in to your hub");
pub const LOGIN_HUB: Text = Text::new("hub 地址", "Hub URL");
pub const LOGIN_HUB_HINT: Text = Text::new(
    "https://niuma.你的账号.workers.dev",
    "https://niuma.your-account.workers.dev",
);
pub const LOGIN_CHANGE_HUB: Text = Text::new("换地址", "Change hub");
pub const LOGIN_EMAIL: Text = Text::new("邮箱", "Email");
pub const LOGIN_EMAIL_HINT: Text = Text::new("部署时填的邮箱", "The email set at deployment");
pub const LOGIN_SEND: Text = Text::new("发送验证码", "Send code");
pub const LOGIN_SENDING: Text = Text::new("正在发送…", "Sending…");
pub const LOGIN_RESEND: Text = Text::new("重新发送", "Resend");
pub const LOGIN_CODE: Text = Text::new("验证码", "Code");
pub const LOGIN_CODE_HINT: Text = Text::new("8 位字母和数字", "8 letters and digits");
pub const LOGIN_SUBMIT: Text = Text::new("登录", "Sign in");
pub const LOGIN_SUBMITTING: Text = Text::new("正在登录…", "Signing in…");
pub const LOGIN_SENT_EMAIL: Text = Text::new(
    "验证码发到邮箱了，10 分钟内有效",
    "Code sent to your email; valid for 10 minutes",
);
pub const LOGIN_SENT_CLI: Text = Text::new(
    "这个 hub 没有配置发信，到主机上运行 niumad login 查看验证码",
    "This hub can't send email. Run niumad login on the primary to see the code",
);
pub const LOGIN_NO_HUB: Text = Text::new("填写 hub 地址", "Enter the hub URL");
pub const LOGIN_BAD_HUB: Text = Text::new("地址不对", "Invalid URL");
pub const LOGIN_NO_EMAIL: Text = Text::new("填写邮箱", "Enter your email");
pub const LOGIN_BAD_EMAIL: Text = Text::new("邮箱格式不对", "Invalid email address");
pub const LOGIN_BAD_CODE: Text = Text::new(
    "验证码是 8 位字母和数字",
    "The code is 8 letters and digits",
);
pub const LOGIN_WRONG_CODE: Text = Text::new("验证码不对或已过期", "Wrong or expired code");
pub const LOGIN_NOT_OWNER: Text = Text::new("这个邮箱不能登录", "This email can't sign in");
pub const LOGIN_LOCKED: Text = Text::new(
    "验证码输错次数太多，UTC 0 点后再试",
    "Too many wrong codes. Try again after 00:00 UTC",
);
pub const LOGIN_MAIL_FAILED: Text = Text::new(
    "验证码邮件没发出去，稍后再试",
    "The code email didn't go out; try again later",
);
pub const SESSION_EXPIRED: Text = Text::new(
    "登录已过期，请重新登录",
    "Your session expired; sign in again",
);
pub const SESSION_UNSAVED: Text = Text::new(
    "登录状态没保存，下次启动要重新登录",
    "Sign-in not saved; you'll have to sign in again next time",
);
pub const APP_FILE_UNREADABLE: Text =
    Text::new("读不了保存的登录状态", "Couldn't read the saved sign-in");
pub const LOGOUT: Text = Text::new("退出登录", "Sign out");

pub const DO_SEND_CODE: Text = Text::new("发送验证码", "send the code");
pub const DO_LOGIN: Text = Text::new("登录", "sign in");
pub const DO_LOGOUT: Text = Text::new("结束 hub 上的会话", "end the session on the hub");
pub const DO_JOIN: Text = Text::new("添加机器", "add the machine");
pub const DO_LOAD_FEED: Text = Text::new("加载消息", "load messages");
pub const DO_SEND: Text = Text::new("发送消息", "send the message");
pub const DO_ACT: Text = Text::new("提交操作", "submit the action");
pub const DO_LOAD_STATUS: Text = Text::new("加载状态", "load the status");
pub const DO_LOAD_TASKS: Text = Text::new("加载任务列表", "load the task list");
pub const DO_LOAD_TASK: Text = Text::new("打开任务", "open the task");
pub const DO_LOAD_SETTINGS: Text = Text::new("读取设置", "load settings");
pub const DO_SAVE_SETTINGS: Text = Text::new("保存设置", "save settings");
pub const DO_LOAD_PROJECTS: Text = Text::new("读取项目", "load projects");
pub const DO_SAVE_PROJECT: Text = Text::new("保存项目", "save the project");
pub const DO_DELETE_PROJECT: Text = Text::new("删除项目", "delete the project");
pub const DO_LIST_FILES: Text = Text::new("读取文件列表", "list files");
pub const DO_READ_FILE: Text = Text::new("读取文件", "read the file");
pub const DO_UPLOAD: Text = Text::new("上传附件", "upload the attachment");
pub const DO_LOAD_MEDIA: Text = Text::new("下载附件", "download the attachment");
pub const DO_LOAD_SECRETS: Text = Text::new("读取密钥列表", "load the secrets");
pub const DO_SET_SECRET: Text = Text::new("保存密钥", "save the secret");
pub const DO_LOAD_HOOKS: Text = Text::new("读取 webhook", "load webhooks");
pub const DO_CREATE_HOOK: Text = Text::new("创建 webhook", "create the webhook");
pub const DO_SAVE_HOOK: Text = Text::new("保存 webhook", "save the webhook");
pub const DO_DELETE_HOOK: Text = Text::new("删除 webhook", "delete the webhook");
pub const DO_GITHUB_SECRET: Text = Text::new("生成 GitHub 密钥", "create the GitHub secret");
pub const DO_LOAD_DELIVERIES: Text = Text::new("读取投递记录", "load deliveries");
pub const DO_REPLAY: Text = Text::new("重新投递", "replay the delivery");
pub const DO_COMMAND_HOST: Text = Text::new("操作机器", "reach the machine");
pub const DO_CHECK_VERSION: Text = Text::new("检查更新", "check for updates");
pub const DO_UPDATE_HOST: Text = Text::new("更新", "update");
pub const WHY_GITHUB_OFFLINE: Text = Text::new("连不上 GitHub", "can't reach GitHub");
pub const WHY_OFFLINE: Text = Text::new("连不上 hub", "can't reach the hub");
pub const WHY_UNAUTHORIZED: Text = Text::new("没有权限", "not allowed");
pub const WHY_UNREADABLE: Text = Text::new(
    "hub 返回的内容看不懂，请更新 app 和 hub",
    "unreadable response from the hub; update the app and the hub",
);

pub const DISCONNECTED: Text = Text::new(
    "和 hub 的连接断了，正在重连",
    "Disconnected from the hub; reconnecting",
);
pub const ALL_TASKS: Text = Text::new("全部任务", "All tasks");
pub const REST_UNTIL: Text = Text::new("休息到…", "Rest until…");
pub const REST_UNTIL_TITLE: Text = Text::new("休息到几点", "Rest until");
pub const REST_UNTIL_LABEL: Text = Text::new("时间", "Time");
pub const REST_UNTIL_HINT: Text = Text::new("HH:MM，比如 14:30", "HH:MM, e.g. 14:30");
pub const REST_START: Text = Text::new("开始休息", "Start resting");
pub const REST_UNTIL_INVALID: Text = Text::new("时间要写成 HH:MM", "Enter the time as HH:MM");

pub const NOTIFY_LOGIN: Text = Text::new(
    "AI 账号需要重新登录",
    "An AI account needs to sign in again",
);
pub const NOTIFY_UNSENT: Text = Text::new("系统通知发不出去", "Couldn't post the notification");

pub fn failed(what: &str, why: &str) -> String {
    say!("{what}失败：{why}", "Couldn't {what}: {why}")
}

pub fn why_busy(seconds: Option<u64>) -> String {
    match seconds {
        Some(seconds) => say!(
            "请求太频繁，{seconds} 秒后再试",
            "Too many requests; try again in {seconds} s"
        ),
        None => say!("请求太频繁，稍后再试", "Too many requests; try again later"),
    }
}

pub fn login_hub(url: &str) -> String {
    say!("连接到 {url}", "Connect to {url}")
}

pub fn login_resend_in(seconds: u32) -> String {
    say!("{seconds} 秒后可重发", "Resend in {seconds} s")
}

pub fn project_tasks(project: &str) -> String {
    say!("{project} 的任务", "{project} tasks")
}

pub fn notify_card(project: &str) -> String {
    say!("{project}：等你决定", "{project}: decision needed")
}

pub fn notify_done(project: &str) -> String {
    say!("{project}：任务完成", "{project}: task done")
}

pub fn notify_failed(project: &str) -> String {
    say!("{project}：任务失败", "{project}: task failed")
}

pub fn notify_digest(project: &str) -> String {
    say!(
        "{project}：休息期间的进展",
        "{project}: progress while resting"
    )
}

pub fn resting_until(time: &str) -> String {
    say!("休息中 · {time} 恢复", "Resting till {time}")
}

pub fn new_task_in(project: &str) -> String {
    say!("在 {project} 新建任务", "New task in {project}")
}

pub fn unread(count: usize) -> String {
    let s = plural(count);
    say!("{count} 条新消息", "{count} new message{s}")
}

/// How long something has been going on.
pub fn duration(seconds: i64) -> String {
    match seconds {
        ..60 => say!("<1 分", "<1m"),
        60..3600 => say!("{} 分", "{}m", seconds / 60),
        3600..86_400 => say!("{} 小时", "{}h", seconds / 3600),
        _ => say!("{} 天", "{}d", seconds / 86_400),
    }
}

/// A file's size.
pub fn size(bytes: u64) -> String {
    match bytes {
        ..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{} KB", bytes / 1024),
        1_048_576..1_073_741_824 => format!("{:.1} MB", bytes as f64 / 1_048_576.0),
        _ => format!("{:.1} GB", bytes as f64 / 1_073_741_824.0),
    }
}

/// How long ago something happened.
pub fn ago(seconds: i64) -> String {
    match seconds {
        ..60 => say!("刚刚", "just now"),
        60..3600 => say!("{} 分钟前", "{}m ago", seconds / 60),
        3600..86_400 => say!("{} 小时前", "{}h ago", seconds / 3600),
        _ => say!("{} 天前", "{}d ago", seconds / 86_400),
    }
}

pub fn hold_rest(time: &str) -> String {
    say!("休息中，{time} 后开始", "Resting; starts after {time}")
}

pub fn hold_no_host(needs: &[String]) -> String {
    say!("没有机器满足：{}", "No machine has: {}", list(needs))
}

pub fn hold_no_account(until: Option<&str>) -> String {
    match until {
        Some(time) => say!(
            "账号额度用完，{time} 恢复",
            "Account quota used up; back at {time}"
        ),
        None => say!("没有可用的账号", "No account available"),
    }
}

pub fn hold_retry(time: &str) -> String {
    say!(
        "上次失败，{time} 重试",
        "Failed last time; retries at {time}"
    )
}

pub const HOLD_ARCHIVED: Text = Text::new("项目已归档", "Project archived");
pub const HOLD_PLANNING: Text = Text::new("正在安排", "Being assigned");
pub const WAITING: Text = Text::new("等待中", "Waiting");
pub const QUEUED: Text = Text::new("排队中", "Queued");
pub const PROPOSED: Text = Text::new("等你批准", "Needs approval");
pub const BLOCKED: Text = Text::new("等你决定", "Needs decision");
pub const DONE: Text = Text::new("已完成", "Done");
pub const FAILED_TASK: Text = Text::new("失败", "Failed");
pub const REJECTED: Text = Text::new("已取消", "Cancelled");

pub fn waiting_on(on: &str) -> String {
    say!("等待：{on}", "Waiting on: {on}")
}

pub fn project_count(count: usize) -> String {
    let s = plural(count);
    say!("{count} 个项目", "{count} project{s}")
}

pub fn open_tasks(count: usize) -> String {
    let s = plural(count);
    say!("{count} 个未完成任务", "{count} open task{s}")
}

pub fn hosts(count: usize, running: usize) -> String {
    let (s, t) = (plural(count), plural(running));
    say!(
        "{count} 台机器，{running} 个任务在跑",
        "{count} machine{s}, {running} task{t} running"
    )
}

// 对话、卡片、总览和项目页
pub const ME: Text = Text::new("我", "You");
pub const HUB: Text = Text::new("系统", "System");
pub const TODAY: Text = Text::new("今天", "Today");
pub const YESTERDAY: Text = Text::new("昨天", "Yesterday");
pub const LOADING: Text = Text::new("加载中…", "Loading…");
pub const MESSAGES: Text = Text::new("消息", "Messages");
pub const NO_MESSAGES: Text = Text::new("还没有消息", "No messages yet");
pub const NO_MESSAGES_HINT: Text = Text::new("在下面写第一条", "Write the first one below");
pub const OPEN_HOSTS: Text = Text::new("去机器页", "Open machines");
pub const COMPOSER: Text = Text::new("消息", "Message");
pub const COMPOSER_HINT: Text = Text::new("发消息，@ 提及成员", "Message, @ to mention");
pub const SEND: Text = Text::new("发送", "Send");
pub const ADD_FILES: Text = Text::new("添加文件", "Add files");
pub const MENTION: Text = Text::new("提及成员", "Mention a member");
pub const SENDING: Text = Text::new("发送中…", "Sending…");
pub const NOT_SENT: Text = Text::new("没发出去", "Not sent");
pub const RETRY: Text = Text::new("重试", "Retry");
pub const REMOVE: Text = Text::new("移除", "Remove");
pub const UPLOADING: Text = Text::new("上传中…", "Uploading…");
pub const UPLOAD_FAILED: Text = Text::new("上传失败", "Upload failed");
pub const FILE_TOO_LARGE: Text = Text::new("超过 25 MB", "Over 25 MB");
pub const FILE_UNREADABLE: Text = Text::new("读不了这个文件", "Couldn't read this file");
pub const PRIMARY_OFFLINE: Text = Text::new(
    "主机离线，上线后处理",
    "The primary is offline; handled once it's back",
);
pub const REST_NO_END: Text = Text::new("休息中，暂不开新任务", "Resting; no new tasks for now");
pub const WAITING_FOR_YOU: Text = Text::new("等你处理", "Waiting for you");
pub const RUNNING_NOW: Text = Text::new("正在运行", "Running");
pub const NOTHING_YET: Text = Text::new(
    "还没有任务，按 ⌘N 交给团队一件事",
    "No tasks yet. Press ⌘N to give the team something to do",
);
pub const PROJECT_SETTINGS: Text = Text::new("项目设置", "Project settings");
pub const RECOMMENDED: Text = Text::new("推荐", "Recommended");
pub const PICK_NONE: Text = Text::new("都不做", "None of these");
pub const REPLY: Text = Text::new("回复", "Reply");
pub const FREE_ANSWER: Text = Text::new("其他回答", "Other answer");
pub const FREE_ANSWER_HINT: Text = Text::new("其他回答，回车发送", "Other answer, Enter to send");
pub const BY_OWNER: Text = Text::new("你的回答", "Your answer");
pub const BY_JUDGE: Text = Text::new("裁判按先例替你决定", "The judge decided from precedent");
pub const BY_GUEST: Text = Text::new("外部 agent 回答", "A guest answered");
pub const SKIPPED: Text = Text::new("已忽略", "Dismissed");
pub const WITHDRAWN: Text = Text::new("已撤回", "Withdrawn");
pub const HANDLED: Text = Text::new("已处理", "Handled");
pub const CORRECT: Text = Text::new("更正", "Correct it");
pub const OVERRULE: Text = Text::new("推翻", "Overrule");

pub fn rest_until_start(time: &str) -> String {
    say!(
        "休息中，{time} 开始新任务",
        "Resting; new tasks start at {time}"
    )
}

/// A day of the feed; the year only when it is not this one.
pub fn date(year: Option<i16>, month: i8, day: i8) -> String {
    let name = month_name(month);
    match year {
        Some(year) => say!("{year} 年 {month} 月 {day} 日", "{name} {day}, {year}"),
        None => say!("{month} 月 {day} 日", "{name} {day}"),
    }
}

pub fn remove_file(name: &str) -> String {
    say!("移除 {name}", "Remove {name}")
}

pub fn card_kind(kind: niuma_core::DecisionKind) -> &'static str {
    match kind {
        niuma_core::DecisionKind::Decision => Text::new("决策", "Decision"),
        niuma_core::DecisionKind::Menu => Text::new("选下一步", "Next step"),
        niuma_core::DecisionKind::Proposals => Text::new("提议的任务", "Proposed tasks"),
    }
    .get()
}

pub fn confirm_picks(count: usize) -> String {
    if count == 0 {
        say!("选好后确认", "Select, then confirm")
    } else {
        say!("确认 {count} 项", "Confirm {count}")
    }
}

pub fn sending_answer(answer: &str) -> String {
    say!("正在发送：{answer}", "Sending: {answer}")
}

// Tasks and task pages.
pub const TASK_SEARCH: Text = Text::new("搜索标题或编号", "Search title or ID");
pub const TASK_ALL: Text = Text::new("全部", "All");
pub const TASK_ALL_PROJECTS: Text = Text::new("全部项目", "All projects");
pub const TASK_FILTER_ACTIVE: Text = Text::new("进行中", "Active");
pub const TASK_FILTER_WAITING: Text = Text::new("等待", "Waiting");
pub const TASK_FILTER_BLOCKED: Text = Text::new("待决定", "Blocked");
pub const TASK_FILTER_PROPOSED: Text = Text::new("待批准", "Proposed");
pub const TASK_LOAD_MORE: Text = Text::new("加载更多", "Load more");
pub const TASK_NO_MATCH: Text = Text::new("没有匹配的任务", "No matching tasks");
pub const TASK_NO_MATCH_HINT: Text =
    Text::new("换个关键词或筛选条件", "Try another search or filter");
pub const TASK_START_NOW: Text = Text::new("立即开始", "Start now");
pub const TASK_START_NOW_HINT: Text = Text::new(
    "提为紧急，休息时间里也会开始",
    "Makes it urgent; starts even during rest hours",
);
pub const TASK_CANCEL: Text = Text::new("取消任务", "Cancel task");
pub const TASK_APPROVE: Text = Text::new("批准", "Approve");
pub const TASK_RETRY: Text = Text::new("重试", "Retry");
pub const TASK_REDO: Text = Text::new("再做一次", "Run again");
pub const TASK_UNDO: Text = Text::new("撤销", "Undo");
pub const TASK_CANCELLED: Text = Text::new("任务已取消", "Task cancelled");
pub const TASK_SUBTASKS_CANCELLED: Text = Text::new(
    "子任务也一起取消了，需要时逐个重试",
    "Subtasks were cancelled too; retry them one by one if needed",
);
pub const TASK_FACTS: Text = Text::new("任务信息", "Task details");
pub const TOGGLE_FACTS: Text = Text::new("切换任务信息栏", "Toggle task details");
pub const RESIZE_FACTS: Text = Text::new("调整任务信息栏宽度", "Resize the task details");
pub const TASK_MEMBER: Text = Text::new("成员", "Member");
pub const TASK_RUNTIME: Text = Text::new("Runtime", "Runtime");
pub const TASK_MACHINE: Text = Text::new("机器", "Machine");
pub const TASK_BRANCH: Text = Text::new("分支", "Branch");
pub const TASK_ISSUE: Text = Text::new("Issue / PR", "Issue / PR");
pub const TASK_SOURCE: Text = Text::new("来源", "Source");
pub const TASK_CREATED: Text = Text::new("创建时间", "Created");
pub const TASK_TIME_USED: Text = Text::new("用时", "Time used");
pub const TASK_FROM_OWNER: Text = Text::new("你", "You");
pub const TASK_FROM_IDLE: Text = Text::new("空闲时自查", "Idle check");
pub const TASK_FROM_SYSTEM: Text = Text::new("系统", "System");
pub const WORKSPACE_NAME: Text = Text::new("工作目录", "Workspace");
pub const WORKSPACE_REFRESH: Text = Text::new("重新读取", "Read again");
pub const WORKSPACE_FILES: Text = Text::new("文件", "Files");
pub const WORKSPACE_GONE: Text = Text::new("已清理，不占空间", "Removed; takes no space");
pub const WORKSPACE_NOT_YET: Text = Text::new("还没有建立", "Not made yet");
pub const WORKSPACE_OWN: Text = Text::new(
    "直接用项目的文件夹，不会清理",
    "The project's own folder; never removed",
);
pub const HOST_AWAY: Text = Text::new("机器不在线", "The machine is offline");
pub const HOST_SILENT: Text = Text::new(
    "机器没有回应，niumad 可能需要更新",
    "No answer from the machine; its niumad may need an update",
);
pub const HUB_TOO_OLD: Text = Text::new(
    "hub 版本太旧，在主机上运行 niumad cloud deploy 更新",
    "The hub is too old; run niumad cloud deploy on the primary",
);
pub const FILE_ADDED: Text = Text::new("新增", "Added");
pub const FILE_MODIFIED: Text = Text::new("修改", "Modified");
pub const FILE_DELETED: Text = Text::new("删除", "Deleted");
pub const FILE_UNSEEN: Text = Text::new("打不开这个文件", "Can't open this file");
pub const FILE_MISSING: Text = Text::new("工作目录里已经没有它了", "No longer in the workspace");
pub const FILE_BINARY: Text = Text::new("不是文本文件", "Not a text file");
pub const FOLDER_EMPTY: Text = Text::new("空文件夹", "Empty folder");
pub const TASK_REQUEST: Text = Text::new("任务内容", "Request");
pub const TASK_PARENT: Text = Text::new("父任务", "Parent task");
pub const TASK_SUBTASKS: Text = Text::new("子任务", "Subtasks");
pub const TASK_TRANSCRIPT: Text = Text::new("会话记录", "Transcript");
pub const TASK_TRANSCRIPT_WAITING: Text = Text::new("正在连接会话…", "Connecting to the session…");
pub const TASK_EARLIER: Text = Text::new("显示更早的记录", "Show earlier entries");
pub const TASK_LATEST: Text = Text::new("跳到最新", "Jump to latest");
pub const TASK_PROMPT: Text = Text::new("给 agent 的指令", "Instructions to the agent");
pub const TASK_THOUGHT: Text = Text::new("思考", "Thinking");
pub const TASK_PLAN: Text = Text::new("计划", "Plan");
pub const TASK_PLAN_TODO: Text = Text::new("未开始", "Not started");
pub const TASK_PLAN_ACTIVE: Text = Text::new("进行中", "In progress");
pub const TOOL_INPUT: Text = Text::new("输入", "Input");
pub const TOOL_OUTPUT: Text = Text::new("输出", "Output");
pub const TOOL_DIFF: Text = Text::new("改动", "Changes");
pub const TOOL_NO_OUTPUT: Text = Text::new("没有输出", "No output");
pub const TOOL_READ: Text = Text::new("读取", "Read");
pub const TOOL_EDIT: Text = Text::new("编辑", "Edit");
pub const TOOL_DELETE: Text = Text::new("删除", "Delete");
pub const TOOL_MOVE: Text = Text::new("移动", "Move");
pub const TOOL_SEARCH: Text = Text::new("搜索", "Search");
pub const TOOL_EXECUTE: Text = Text::new("执行", "Run");
pub const TOOL_THINK: Text = Text::new("思考", "Think");
pub const TOOL_FETCH: Text = Text::new("抓取", "Fetch");
pub const TOOL_OTHER: Text = Text::new("工具", "Tool");
pub const TOOL_PENDING: Text = Text::new("等待执行", "Pending");
pub const TOOL_RUNNING: Text = Text::new("执行中", "Running");
pub const TASK_RUN_NEEDS_DECISION: Text = Text::new("需要决定", "Needs decision");
pub const TASK_RUN_DELEGATED: Text = Text::new("拆了子任务", "Split into subtasks");
pub const TASK_RUN_ERROR: Text = Text::new("出错", "Error");
pub const TASK_MESSAGE: Text = Text::new("给这个任务留言", "Message about this task");
pub const TASK_SEND: Text = Text::new("发送", "Send");
pub const TASK_HINT_RUNNING: Text = Text::new(
    "任务正在运行，消息会直接送进当前会话",
    "The task is running; your message goes into the current session",
);
pub const TASK_HINT_BLOCKED: Text = Text::new(
    "发送的内容会作为对卡片的回答",
    "What you send answers the card",
);
pub const TASK_HINT_CLOSED: Text =
    Text::new("发消息会让任务重新打开", "A message reopens the task");
pub const TASK_HINT_QUEUED: Text = Text::new(
    "下次运行时 agent 会看到",
    "The agent sees it on the next run",
);

pub const GITHUB_EXPAND: Text = Text::new("占满窗口", "Fill the window");
pub const GITHUB_SHRINK: Text = Text::new("恢复分屏", "Back to the split");
pub const GITHUB_CLOSE: Text = Text::new("关闭 GitHub 面板", "Close GitHub");
pub const COMMIT_NOWHERE: Text = Text::new("不知道这个提交在哪个仓库", "Unknown repository");
pub const COMMIT_NOWHERE_NOTE: Text = Text::new(
    "在项目设置里填写仓库后就能打开",
    "Commits open once the project's settings name its repositories",
);
pub const RESIZE_GITHUB: Text = Text::new("调整 GitHub 面板宽度", "Resize GitHub");
pub const RESIZE_REPORTS: Text = Text::new("调整报告列表宽度", "Resize the list of reports");

pub fn github_run(id: &str) -> String {
    say!("运行 {id}", "run {id}")
}

pub const PICK_MODEL: Text = Text::new("选模型和思考深度", "Pick a model and thinking level");
pub const SEARCH_MODELS: Text = Text::new("搜索模型", "Search models");
pub const EFFORT: Text = Text::new("思考深度", "Thinking");
pub const EFFORT_DEFAULT: Text = Text::new("默认", "Default");
pub const EFFORT_OFF: Text = Text::new("不思考", "No thinking");
pub const EFFORT_MINIMAL: Text = Text::new("极低", "Minimal");
pub const EFFORT_LOW: Text = Text::new("低", "Low");
pub const EFFORT_MEDIUM: Text = Text::new("中", "Medium");
pub const EFFORT_HIGH: Text = Text::new("高", "High");
pub const EFFORT_XHIGH: Text = Text::new("很高", "Extra high");
pub const EFFORT_MAX: Text = Text::new("最高", "Max");
pub const EFFORT_AUTO: Text = Text::new("自动", "Auto");

/// A thinking level by its id at the runtime; one not known keeps its id.
pub fn effort(level: &str) -> &str {
    match level {
        "off" | "none" => EFFORT_OFF.get(),
        "minimal" => EFFORT_MINIMAL.get(),
        "low" => EFFORT_LOW.get(),
        "medium" => EFFORT_MEDIUM.get(),
        "high" => EFFORT_HIGH.get(),
        "xhigh" => EFFORT_XHIGH.get(),
        "max" => EFFORT_MAX.get(),
        "auto" | "default" => EFFORT_AUTO.get(),
        other => other,
    }
}

pub fn thinking_level(level: &str) -> String {
    say!("思考深度：{level}", "Thinking: {level}")
}

/// The model a runtime picks by itself; it does not say which one that is.
pub fn default_model(runtime: &str) -> String {
    say!("{runtime} 默认模型", "{runtime} default")
}

pub fn in_project(name: &str) -> String {
    say!("项目：{name}", "Project: {name}")
}

/// The head of a finished run in the history.
pub fn run_ended(result: &str) -> String {
    say!("运行结束：{result}", "Run ended: {result}")
}

pub fn task_step(steps: u32) -> String {
    say!("第 {steps} 步", "Step {steps}")
}

pub fn workspace_in_use(size: &str) -> String {
    say!("使用中 · {size}", "In use · {size}")
}

pub fn workspace_open(size: &str) -> String {
    say!(
        "{size} · 任务结束后清理",
        "{size} · Removed after the task ends"
    )
}

pub fn workspace_until(size: &str, left: &str) -> String {
    say!("{size} · {left}后自动清理", "{size} · Removed in {left}")
}

pub fn workspace_due(size: &str) -> String {
    say!("{size} · 即将自动清理", "{size} · About to be removed")
}

/// Why a closed task's workspace stays: what in it is nowhere else.
pub fn workspace_kept(size: &str, uncommitted: u32, unpushed: u32) -> String {
    match (uncommitted, unpushed) {
        (0, 0) => say!(
            "{size} · 有没推送的内容，不会自动清理",
            "{size} · Kept: has work that is not pushed"
        ),
        (files, 0) => say!(
            "{size} · {files} 个文件没提交，不会自动清理",
            "{size} · Kept: {files} uncommitted"
        ),
        (0, commits) => say!(
            "{size} · {commits} 个提交没推送，不会自动清理",
            "{size} · Kept: {commits} unpushed"
        ),
        (files, commits) => say!(
            "{size} · {files} 个文件没提交、{commits} 个提交没推送，不会自动清理",
            "{size} · Kept: {files} uncommitted, {commits} unpushed"
        ),
    }
}

pub fn workspace_changed(count: usize) -> String {
    say!("改动 {count}", "Changes {count}")
}

pub fn folder_more(count: u32) -> String {
    say!("还有 {count} 项没有列出", "{count} more not listed")
}

pub fn file_cut(size: &str) -> String {
    say!("共 {size}，只显示开头", "{size}; only its start is shown")
}

pub fn task_look_again(time: &str) -> String {
    say!("{time} 再查看", "Checks again at {time}")
}

pub fn task_priority(label: &str) -> String {
    say!("优先级 {label}", "{label} priority")
}

pub fn task_from_routine(name: &str) -> String {
    say!("例行任务 {name}", "Routine {name}")
}

pub fn task_from_followup(id: &str) -> String {
    say!("{id} 的后续", "Follow-up to {id}")
}

pub fn task_from_guest(name: &str) -> String {
    say!("外部 agent {name}", "Guest {name}")
}

pub fn task_from_webhook(name: &str) -> String {
    format!("{name} webhook")
}

// 设置、项目设置和机器页
pub const SAVE: Text = Text::new("保存", "Save");
pub const SAVED: Text = Text::new("已保存", "Saved");
pub const EDIT: Text = Text::new("编辑", "Edit");
pub const ADD: Text = Text::new("添加", "Add");
pub const DELETE: Text = Text::new("删除", "Delete");
pub const CLOSE: Text = Text::new("关闭", "Close");
pub const PICTURE: Text = Text::new("图片", "Picture");
pub const ZOOM_IN: Text = Text::new("放大", "Zoom in");
pub const ZOOM_OUT: Text = Text::new("缩小", "Zoom out");
pub const ZOOM_FIT: Text = Text::new(
    "在适应窗口和原始大小之间切换",
    "Switch between fitted and actual size",
);
pub const ZOOM_FITTED: Text = Text::new("适应窗口", "Fitted");

pub fn enlarge(name: &str) -> String {
    say!("放大 {name}", "Enlarge {name}")
}
pub const COPY: Text = Text::new("复制", "Copy");
pub const COPIED: Text = Text::new("已复制", "Copied");
pub const AUTO: Text = Text::new("自动", "Auto");
pub const DISABLED: Text = Text::new("已停用", "Disabled");
pub const FORM_INVALID: Text = Text::new("有几项填得不对", "Some fields need fixing");
pub const CHANGED_ELSEWHERE: Text = Text::new(
    "别处改过这一项，保存会覆盖",
    "Changed elsewhere; saving overwrites it",
);
pub const PICK_ONE: Text = Text::new("选一项", "Pick one");
pub const NAME: Text = Text::new("名称", "Name");
pub const NAME_TAKEN: Text = Text::new("这个名称已经用了", "This name is already taken");
pub const SLUG_HINT: Text = Text::new("小写字母、数字和 -", "Lowercase letters, digits and -");
pub const URL: Text = Text::new("地址", "URL");
pub const URL_INVALID: Text = Text::new(
    "地址以 https:// 或 http:// 开头",
    "URLs start with https:// or http://",
);
pub const ENV: Text = Text::new("环境变量", "Environment variables");
pub const ENV_HINT: Text = Text::new(
    "每行一个 KEY=VALUE，${名称} 引用密钥",
    "One KEY=VALUE per line; ${NAME} reads a secret",
);
pub const HEADERS: Text = Text::new("请求头", "Headers");
pub const HEADERS_HINT: Text = Text::new(
    "每行一个 名称=值，${名称} 引用密钥",
    "One name=value per line; ${NAME} reads a secret",
);
pub const ARGS: Text = Text::new("参数", "Arguments");
pub const ARGS_HINT: Text = Text::new("每行一个", "One per line");
pub const COMMAND: Text = Text::new("启动命令", "Start command");
pub const COMMAND_HINT: Text = Text::new(
    "每行一个词，第一行是程序",
    "One word per line, the program first",
);
pub const COMMAND_MISSING: Text = Text::new("写启动命令", "Enter the start command");
pub const MODEL: Text = Text::new("模型", "Model");
pub const MODEL_DEFAULT: Text = Text::new("默认模型", "Default model");
pub const RUNTIME_DEFAULT: Text = Text::new("按默认顺序", "Default order");
pub const RUNTIME_MISSING: Text = Text::new("选一个 runtime", "Pick a runtime");
pub const ORDER_FOLLOWS: Text =
    Text::new("没选，按默认顺序", "None picked; uses the default order");
pub const ORDER_EMPTY: Text = Text::new(
    "没选，在已安装的里自动挑，有 Oh My Pi 时先用它",
    "None picked; an installed one is used, Oh My Pi first",
);
pub const ORDER_GRIP_HINT: Text =
    Text::new("拖动，或按 ↑↓ 调整顺序", "Drag, or press ↑↓ to reorder");

pub const VERSION: Text = Text::new("版本", "Version");
pub const VERSION_HINT: Text = Text::new(
    "其他机器上的 niumad 在“机器”页更新",
    "Update niumad on your machines from the Machines page",
);
pub const VERSION_APP: Text = Text::new("Niuma app", "Niuma app");
pub const VERSION_CHECK: Text = Text::new("检查更新", "Check for updates");
pub const VERSION_CHECKING: Text = Text::new("正在检查更新", "Checking for updates");
pub const VERSION_DOWNLOAD: Text = Text::new("下载", "Download");
pub const VERSION_LATEST: Text = Text::new("已是最新版本", "Up to date");
pub const VERSION_NONE: Text = Text::new("还没有发布过版本", "Nothing released yet");

/// A version and what there is to say about it.
pub fn version(version: &str, remark: &str) -> String {
    format!("{version} · {remark}")
}

pub fn version_offered(latest: &str) -> String {
    say!("有新版本 {latest}", "{latest} is available")
}

pub const GENERAL_YOU: Text = Text::new("你", "You");
pub const OWNER_NAME: Text = Text::new("称呼", "Name");
pub const OWNER_NAME_HINT: Text = Text::new("agent 这样称呼你", "What agents call you");
pub const OWNER_GITHUB: Text = Text::new("GitHub 账号", "GitHub account");
pub const OWNER_GITHUB_HINT: Text = Text::new(
    "用来认出哪些 issue 和 PR 是你的",
    "Tells which issues and PRs are yours",
);
pub const GITHUB_INVALID: Text = Text::new(
    "GitHub 账号只有字母、数字和 -",
    "GitHub accounts use letters, digits and -",
);
pub const LANGUAGE: Text = Text::new("语言", "Language");
pub const LANGUAGE_HINT: Text = Text::new(
    "界面、agent 回复和报告用的语言",
    "For the interface, agents' replies and reports",
);
pub const LANGUAGE_ZH: Text = Text::new("中文", "中文");
pub const LANGUAGE_EN: Text = Text::new("English", "English");
pub const TIMEZONE: Text = Text::new("时区", "Time zone");
pub const TIMEZONE_HINT: Text = Text::new(
    "例如 Asia/Shanghai，休息时间按它算",
    "e.g. Asia/Shanghai; rest hours use it",
);
pub const AUTONOMY: Text = Text::new("自主程度", "Autonomy");
pub const AUTONOMY_HINT: Text = Text::new(
    "团队不问你能决定多少",
    "How much the team decides without asking",
);
pub const LEVELS: [(Text, Text); 3] = [
    (
        Text::new("起步", "Onboarding"),
        Text::new(
            "没让做的事成批给你批准，判断只在旁边记录",
            "Unrequested work comes to you in batches to approve; judgments are only recorded",
        ),
    ),
    (
        Text::new("协助", "Assisted"),
        Text::new(
            "有先例的事自己定，其余问你",
            "Decides what has precedent and asks you the rest",
        ),
    ),
    (
        Text::new("自主", "Autonomous"),
        Text::new(
            "尽量自己定，只把拿不准的问你",
            "Decides as much as it can; asks only when unsure",
        ),
    ),
];
pub const RUN_TIMEOUT: Text = Text::new("单次运行上限（分钟）", "Run time limit (min)");
pub const RUN_STALL: Text = Text::new("无响应超时（分钟）", "Stall timeout (min)");
pub const RUN_CHECKPOINT: Text = Text::new("收尾时间（分钟）", "Wrap-up time (min)");
pub const RUN_CHECKPOINT_HINT: Text = Text::new(
    "超时前留给 agent 记进度",
    "Left before the limit to note progress",
);
pub const RUN_ATTEMPTS: Text = Text::new("最多尝试次数", "Max attempts");
pub const RUN_FOLLOWUPS: Text = Text::new("后续任务层数", "Follow-up depth");
pub const RUN_FOLLOWUPS_HINT: Text = Text::new(
    "任务派生任务最多几层",
    "How many levels tasks can spawn tasks",
);
pub const RUN_REMINDERS: Text = Text::new("催结果次数", "Result reminders");
pub const RUN_REMINDERS_HINT: Text = Text::new(
    "agent 停下却没交结果时再问几次",
    "Times to ask again when an agent stops without a result",
);
pub const MODELS: Text = Text::new("对话和判断", "Chat and judging");
pub const MODELS_HINT: Text = Text::new(
    "回复频道消息和代你做判断用的模型",
    "Models that reply in channels and judge on your behalf",
);
pub const BRAIN_RUNTIME: Text = Text::new("对话用的 runtime", "Chat runtime");
pub const JUDGE: Text = Text::new("让判断模型代你回答", "Let a judge model answer for you");
pub const JUDGE_HINT: Text = Text::new(
    "按自主程度决定它的回答是否生效",
    "Autonomy decides whether its answers take effect",
);
pub const JUDGE_RUNTIME: Text = Text::new("判断用的 runtime", "Judge runtime");
pub const IDLE: Text = Text::new("空闲时", "When idle");
pub const IDLE_HINT: Text = Text::new("队列空了以后做什么", "What to do once the queue is empty");
pub const IDLE_ENABLED: Text = Text::new("空闲时找活干", "Find work when idle");
pub const IDLE_MODE: Text = Text::new("方式", "Mode");
pub const IDLE_MODE_HINT: Text = Text::new(
    "给你列几个选项，或直接开始",
    "Offer you a few options, or just start",
);
pub const IDLE_MENU: Text = Text::new("列选项让我挑", "Offer options");
pub const IDLE_EXPLORE: Text = Text::new("直接开始", "Just start");
pub const IDLE_AFTER: Text = Text::new("空闲多久开始（分钟）", "Idle before start (min)");
pub const IDLE_COOLDOWN: Text = Text::new("没回复时隔多久再问（分钟）", "Ask again after (min)");
pub const IDLE_PROJECTS: Text = Text::new("项目范围", "Projects");
pub const IDLE_PROJECTS_HINT: Text = Text::new(
    "一个不选就是所有未归档的项目",
    "Pick none to cover every project that isn't archived",
);
pub const LIMITS: Text = Text::new("运行限制", "Run limits");
pub const LIMITS_HINT: Text = Text::new(
    "同时运行多少 agent，每次跑多久，失败后试几次",
    "How many agents run at once, for how long, and how many retries",
);
pub const OWNER_PARALLEL: Text = Text::new("你在用电脑时", "While you use the machine");
pub const OWNER_PARALLEL_HINT: Text = Text::new(
    "留空按核数和内存算，0 表示不开新任务",
    "Empty: by cores and memory. 0: no new tasks",
);
pub const RESOURCES: Text = Text::new("机器资源", "Machine resources");
pub const RESOURCES_HINT: Text = Text::new(
    "超过这些线就少开或不开新任务",
    "Past these lines, fewer or no new tasks start",
);
pub const DISK_MIN: Text = Text::new("磁盘保留（GB）", "Disk to keep free (GB)");
pub const DISK_MIN_HINT: Text = Text::new(
    "低于它时清理并少开任务",
    "Below this, clean up and start fewer tasks",
);
pub const DISK_HARD: Text = Text::new("磁盘下限（GB）", "Disk floor (GB)");
pub const DISK_HARD_HINT: Text = Text::new("低于它时不开新任务", "Below this, start no new tasks");
pub const MEM_MIN: Text = Text::new("空闲内存下限（%）", "Min free memory (%)");
pub const MEM_LOW: Text = Text::new("内存偏低（%）", "Low memory (%)");
pub const MEM_LOW_HINT: Text = Text::new("低于它时只开一个", "Below this, start only one");
pub const MEM_PER_AGENT: Text = Text::new("每个 agent 预留内存（GB）", "Memory per agent (GB)");
pub const LOAD_MID: Text = Text::new("负载偏高", "High load");
pub const LOAD_HINT: Text = Text::new(
    "每个核的负载，超过就少开",
    "Load per core; past it, start fewer",
);
pub const LOAD_HIGH: Text = Text::new("负载过高", "Overload");
pub const LOAD_HEAVY: Text = Text::new("开重任务的负载上限", "Heavy task max load");

pub const MEMBERS_EMPTY: Text = Text::new("还没有成员", "No members yet");
pub const MEMBER_ADD: Text = Text::new("添加成员", "Add member");
pub const MEMBER_NEW: Text = Text::new("新成员", "New member");
pub const MEMBER_ID: Text = Text::new("标识", "ID");
pub const MEMBER_ID_HINT: Text = Text::new(
    "小写字母、数字和 -，建好后不能改",
    "Lowercase letters, digits and -; can't change later",
);
pub const MEMBER_ID_INVALID: Text = Text::new(
    "标识只能用小写字母、数字和 -，以字母开头",
    "Use lowercase letters, digits and -, starting with a letter",
);
pub const MEMBER_ID_TAKEN: Text = Text::new("已经有这个成员了", "This member already exists");
pub const MEMBER_NAME_PLACEHOLDER: Text = Text::new("工程师", "Engineer");
pub const MEMBER_ABOUT: Text = Text::new("职责", "Role");
pub const MEMBER_ABOUT_PLACEHOLDER: Text = Text::new(
    "一句话，分派任务时参考",
    "One line, used when assigning tasks",
);
pub const MEMBER_PROFILE: Text = Text::new("工作说明", "Instructions");
pub const MEMBER_PROFILE_HINT: Text = Text::new("每次运行都会带上", "Sent with every run");
pub const MEMBER_PROFILE_LOADING: Text = Text::new("正在读取工作说明", "Loading instructions");
pub const MEMBER_RUNTIME: Text = Text::new("Runtime", "Runtime");
pub const MEMBER_RUNTIME_HINT: Text = Text::new(
    "项目指定了 runtime 时，先用项目的",
    "A project's own runtimes go first",
);
pub const MEMBER_FALLBACK: Text = Text::new("备用 runtime", "Fallback runtimes");
pub const MEMBER_FALLBACK_HINT: Text = Text::new(
    "前面的用不了时按顺序换，用各自的默认模型",
    "Tried in order when the ones before can't run, each with its default model",
);
pub const MEMBER_FALLBACK_NONE: Text = Text::new(
    "没选，用不了时等它恢复",
    "None; tasks wait until the runtime works again",
);

/// What an empty model means; `usual` is the one set for the runtime.
pub fn member_model_hint(runtime: &str, usual: Option<&str>) -> String {
    match usual {
        Some(model) => say!(
            "留空用 {runtime} 的默认模型 {model}",
            "Empty uses {runtime}'s default model, {model}"
        ),
        None => say!(
            "留空用 {runtime} 的默认模型",
            "Empty uses {runtime}'s default model"
        ),
    }
}

/// Said while a runtime's models are not known; `example` may be empty.
pub fn member_model_unknown(runtime: &str, example: &str) -> String {
    if example.is_empty() {
        say!(
            "还没读到 {runtime} 的模型列表，可以直接输入；留空用默认模型",
            "{runtime}'s models aren't known yet; type one, or leave empty for its default"
        )
    } else {
        say!(
            "还没读到 {runtime} 的模型列表，可以直接输入，如 {example}；留空用默认模型",
            "{runtime}'s models aren't known yet; type one, like {example}, or leave empty for its default"
        )
    }
}

pub fn runtime_turned_off(name: &str) -> String {
    say!("{name} 已停用", "{name} is disabled")
}

pub fn runtime_absent(name: &str) -> String {
    say!(
        "没有机器装了 {name}",
        "{name} is not installed on any machine"
    )
}

pub fn level(level: niuma_core::Autonomy) -> &'static str {
    LEVELS[match level {
        niuma_core::Autonomy::Onboarding => 0,
        niuma_core::Autonomy::Assisted => 1,
        niuma_core::Autonomy::Autonomous => 2,
    }]
    .0
    .get()
}

pub fn follows_team(level: &str) -> String {
    say!("跟随团队（{level}）", "Team's ({level})")
}

pub const DEFAULT_ORDER: Text = Text::new("默认顺序", "Default order");
pub const DEFAULT_ORDER_HINT: Text = Text::new(
    "成员和项目没指定时按这个顺序挑 runtime",
    "Runtimes are picked in this order when a member or project sets none",
);
pub const RUNTIME_ADD: Text = Text::new("添加 runtime", "Add runtime");
pub const RUNTIME_NEW: Text = Text::new("新 runtime", "New runtime");
pub const RUNTIME_ID: Text = Text::new("标识", "ID");
pub const RUNTIME_DELETE_BODY: Text = Text::new(
    "成员和默认顺序里也会去掉它",
    "It's also removed from members and the default order",
);
pub const DELETE_RUNTIME: Text = Text::new("删除 runtime", "Delete runtime");
pub const NO_MACHINE_HAS_IT: Text = Text::new("没有机器装了它", "Not installed on any machine");
pub const RUNTIMES_ABSENT: Text = Text::new(
    "还没安装，装好后会自动出现在上面；命令不在 PATH 里的，点开填启动命令",
    "Not installed yet; they appear above once they are. Open one to set its command if it is not on PATH",
);
pub const OPTIONS: Text = Text::new("选项", "Options");
pub const OPTIONS_HINT: Text = Text::new(
    "每行一个 名称=值，开会话时传给 runtime",
    "One name=value per line, passed to the runtime at session start",
);
pub const PROTOCOL: Text = Text::new("ACP 版本", "ACP version");
pub const PROTOCOL_AUTO: Text = Text::new("自动", "Auto");

pub fn command_built_in(command: &str) -> String {
    say!(
        "留空用内置命令：{command}",
        "Empty uses the built-in command: {command}"
    )
}

pub fn negotiated(protocol: Option<u16>) -> String {
    match protocol {
        Some(version) => say!("上次用的是 v{version}", "Last used v{version}"),
        None => say!("还没开过会话", "No session yet"),
    }
}

pub fn runtime_meta(protocol: Option<u16>, version: Option<&str>, hosts: &[String]) -> String {
    let mut parts = Vec::with_capacity(3);
    if let Some(protocol) = protocol {
        parts.push(format!("ACP v{protocol}"));
    }
    if let Some(version) = version {
        parts.push(version.to_owned());
    }
    parts.push(if hosts.is_empty() {
        NO_MACHINE_HAS_IT.get().to_owned()
    } else {
        list(hosts)
    });
    parts.join(" · ")
}

pub const MCP: Text = Text::new("MCP server", "MCP servers");
pub const MCP_HINT: Text = Text::new("每次运行都会接上", "Connected on every run");
pub const MCP_EMPTY: Text = Text::new("还没有 MCP server", "No MCP servers yet");
pub const MCP_ADD: Text = Text::new("添加 MCP server", "Add MCP server");
pub const MCP_NEW: Text = Text::new("新 MCP server", "New MCP server");
pub const MCP_KIND: Text = Text::new("连接方式", "Connection");
pub const MCP_STDIO: Text = Text::new("命令", "Command");
pub const MCP_DELETE_BODY: Text =
    Text::new("之后的运行不再接它", "Later runs no longer connect to it");
pub const DELETE_MCP: Text = Text::new("删除 MCP server", "Delete MCP server");

pub const ACCOUNT_ADD: Text = Text::new("添加账号", "Add account");
pub const ACCOUNT_NEW: Text = Text::new("新账号", "New account");
pub const ACCOUNT_EMPTY: Text = Text::new(
    "没添加账号，各机器用 CLI 自带的登录",
    "No accounts; each machine uses its CLI's own sign-in",
);
pub const ACCOUNT_ID: Text = Text::new("标识", "ID");
pub const ACCOUNT_LABEL: Text = Text::new("备注", "Label");
pub const ACCOUNT_LABEL_HINT: Text = Text::new("例如 工作账号", "e.g. Work account");
pub const ACCOUNT_PRIORITY_HINT: Text = Text::new("数字大的先用", "Higher numbers are used first");
pub const ACCOUNT_LOGIN: Text = Text::new("登录命令", "Sign-in command");

pub fn account_login_title(id: &str) -> String {
    say!("登录「{id}」", "Sign in \"{id}\"")
}

pub const ACCOUNT_LOGIN_HINT: Text = Text::new(
    "在要用这个账号的机器上运行，登录一次",
    "Run once on each machine that uses this account, to sign in",
);
pub const ACCOUNT_DELETE_BODY: Text = Text::new(
    "机器上已经登录的目录不会删除",
    "Signed-in folders on machines are kept",
);
pub const DELETE_ACCOUNT: Text = Text::new("删除账号", "Delete account");
pub const ACCOUNT_OK: Text = Text::new("可用", "Available");
pub const ACCOUNT_COOLDOWN: Text = Text::new("额度用完", "Quota used up");
pub const ACCOUNT_NEEDS_LOGIN: Text = Text::new("需要重新登录", "Needs sign-in");
pub const ACCOUNT_OFF: Text = Text::new("已停用", "Disabled");

pub fn account_cooldown_until(time: &str) -> String {
    say!("额度用完，{time} 恢复", "Quota used up; back {time}")
}

pub fn priority_of(priority: i32) -> String {
    format!("{PRIORITY} {priority}")
}

pub fn on_host(host: &str, state: &str) -> String {
    say!("{host} {state}", "{host}: {state}")
}

pub fn account_on_host(name: &str, runtime: &str, state: &str) -> String {
    say!("{name}（{runtime}）{state}", "{name} ({runtime}) {state}")
}

pub const SECRETS: Text = Text::new("密钥", "Secrets");
pub const SECRETS_HINT: Text = Text::new(
    "加密后存在 hub 上，只给机器读；这里看不到已保存的值",
    "Stored encrypted on the hub, readable only by machines. Saved values can't be viewed here",
);
pub const SECRET_EMPTY: Text = Text::new("还没有密钥", "No secrets yet");
pub const SECRET_NAME: Text = Text::new("名称", "Name");
pub const SECRET_VALUE: Text = Text::new("值", "Value");
pub const SECRET_SAVE: Text = Text::new("保存密钥", "Save secret");
pub const SECRET_NAME_INVALID: Text = Text::new(
    "字母、数字和 _，不能以数字开头",
    "Letters, digits and _, not starting with a digit",
);
pub const SECRET_VALUE_MISSING: Text = Text::new("写密钥的值", "Enter the value");
pub const SECRET_DELETE_BODY: Text = Text::new(
    "引用它的账号和 MCP server 会读不到值",
    "Accounts and MCP servers that use it can no longer read it",
);
pub const DELETE_SECRET: Text = Text::new("删除密钥", "Delete secret");

pub const NOTIFY_SYSTEM: Text = Text::new("系统通知", "System notifications");
pub const NOTIFY_ON: Text = Text::new("已开启", "On");
pub const NOTIFY_OFF: Text = Text::new("未开启", "Off");
pub const NOTIFY_NOT_ASKED: Text = Text::new(
    "未开启。打开时系统会问你是否允许",
    "Off. The system asks for your permission when you turn them on",
);
pub const NOTIFY_ASKING: Text = Text::new(
    "等你在系统弹出的提示里选择“允许”",
    "Choose Allow in the system's prompt",
);
pub const NOTIFY_DENIED: Text = Text::new("未开启，被系统拦截了", "Off, blocked by the system");
pub const NOTIFY_UNAVAILABLE: Text = Text::new(
    "不可用：直接运行的程序发不了系统通知，请打开打包好的 niuma.app",
    "Unavailable: the system takes notifications only from the bundled app. Open niuma.app",
);
pub const NOTIFY_BLOCKED: Text =
    Text::new("系统不允许 Niuma 发通知", "Niuma isn't allowed to notify");
pub const NOTIFY_BLOCKED_HINT: Text = Text::new(
    "在系统设置里允许后，回来打开上面的开关",
    "Allow it in System Settings, then turn the switch above on",
);
pub const NOTIFY_OPEN_SETTINGS: Text = Text::new("打开系统设置", "Open System Settings");
pub const NOTIFY_TEST: Text = Text::new("测试通知", "Test notification");
pub const NOTIFY_TEST_HINT: Text = Text::new(
    "没看到的话，检查系统设置里的通知样式和专注模式",
    "If none shows, check the alert style and Focus in System Settings",
);
pub const NOTIFY_TEST_SEND: Text = Text::new("发送测试通知", "Send a test");
pub const NOTIFY_TEST_TITLE: Text = Text::new("Niuma 测试通知", "Niuma test notification");
pub const NOTIFY_TEST_BODY: Text = Text::new("系统通知可以正常显示", "System notifications work");
pub const NOTIFY_KINDS: Text = Text::new("通知内容", "What to notify about");
pub const NOTIFY_KINDS_HINT: Text = Text::new("所有电脑共用", "Shared by all your computers");
pub const NOTIFY_DECISIONS: Text = Text::new("有事等你决定", "A decision is waiting for you");
pub const NOTIFY_RESULTS: Text =
    Text::new("你交代的任务有结果", "A task you asked for has a result");
pub const NOTIFY_LOGINS: Text = Text::new(
    "AI 账号需要重新登录",
    "An AI account needs to sign in again",
);

pub const GATE_APPROVABLE: Text = Text::new("要你在卡片上同意", "Needs your approval");
pub const GATE_NEVER: Text = Text::new("任何时候都不行", "Never allowed");
pub const GATE_DEFAULT_BRANCH: Text = Text::new(
    "推送到 main、master 或默认分支",
    "Push to main, master or the default branch",
);
pub const GATE_EXTRA: Text = Text::new("另外禁止的命令", "Also blocked");
pub const GATE_EXTRA_HINT: Text = Text::new(
    "每行一条，按命令开头匹配；同意也不放行",
    "One per line, matched from the start; approval doesn't unblock them",
);

pub const REST_ENABLED: Text = Text::new("按时段休息", "Rest on a schedule");
pub const REST_WINDOWS: Text = Text::new(
    "时段（不选星期就是每天）",
    "Time ranges (no days means every day)",
);
pub const REST_NO_WINDOWS: Text = Text::new("没有时段", "No time ranges");
pub const REST_ADD: Text = Text::new("添加时段", "Add time range");
pub const REST_REMOVE: Text = Text::new("删除时段", "Remove time range");
pub const REST_TO: Text = Text::new("到", "to");
pub const REST_BEGIN: Text = Text::new("开始时间", "Start time");
pub const REST_END: Text = Text::new("结束时间", "End time");
pub const REST_OVERNIGHT: Text = Text::new("到第二天", "next day");
pub const REST_DAYS_OFF: Text = Text::new("全天休息", "Days off");
pub const REST_EXCEPT: Text = Text::new("休息时照常", "Still runs while resting");
pub const REST_EXCEPT_URGENT: Text = Text::new("你建的紧急任务", "Urgent tasks you create");
pub const REST_EXCEPT_CHAT: Text = Text::new("回复你的消息", "Replies to your messages");
pub const REST_EXCEPT_WEBHOOK: Text =
    Text::new("webhook 来的紧急任务", "Urgent tasks from webhooks");
pub const REST_HAPPENS: Text = Text::new("休息时会怎样", "What happens while resting");
pub const REST_RUNNING: Text = Text::new(
    "正在运行的任务跑完这一轮",
    "Running tasks finish their current turn",
);
pub const REST_QUEUED: Text = Text::new(
    "新任务排队，通知先不发",
    "New tasks queue and notifications wait",
);
pub const REST_DIGEST: Text = Text::new("休息结束时发一份汇总", "A summary arrives when rest ends");
pub const REST_INVALID: Text = Text::new("时间写成 HH:MM", "Enter the time as HH:MM");
pub const REST_FOREVER: Text = Text::new("一直在休息", "Always resting");
pub const REST_NEVER: Text = Text::new("不会自动休息", "Never rests automatically");
pub const REST_PREVIEW_WAITS: Text = Text::new(
    "时段填对后显示下次休息时间",
    "Fill in the times to see the next rest",
);

pub fn day_after(time: &str) -> String {
    say!("后天 {time}", "in 2 days {time}")
}

pub fn resting_now(until: &str) -> String {
    say!("现在在休息，{until} 恢复", "Resting now; back {until}")
}

pub fn rest_next(start: &str, end: Option<&str>) -> String {
    match end {
        Some(end) => say!(
            "{start} 开始休息，{end} 恢复",
            "Rest starts {start}, ends {end}"
        ),
        None => say!("{start} 开始休息", "Rest starts {start}"),
    }
}

pub fn rest_manual(line: &str) -> String {
    say!("手动切换中：{line}", "Switched manually: {line}")
}

pub fn unknown_timezone(name: &str) -> String {
    say!("没有时区 {name}", "Unknown time zone {name}")
}

pub fn at_most(most: f64) -> String {
    say!("最大 {most}", "At most {most}")
}

pub fn not_a_number(least: &str) -> String {
    say!(
        "填不小于 {least} 的数",
        "Enter a number of at least {least}"
    )
}

pub fn not_a_pair(line: &str) -> String {
    say!(
        "这一行要写成 名称=值：{line}",
        "Write this line as name=value: {line}"
    )
}

pub fn enable(name: &str) -> String {
    say!("启用 {name}", "Enable {name}")
}

pub fn order_add(name: &str) -> String {
    say!("添加 {name}", "Add {name}")
}

pub fn order_drop(name: &str) -> String {
    say!("去掉 {name}", "Remove {name}")
}

pub fn order_grip(name: &str) -> String {
    say!("调整 {name} 的顺序", "Reorder {name}")
}

pub fn edit_title(name: &str) -> String {
    say!("编辑「{name}」", "Edit \"{name}\"")
}

pub fn delete_title(name: &str) -> String {
    say!("删除「{name}」？", "Delete \"{name}\"?")
}

pub const PROJECT_BASICS: Text = Text::new("基本", "Basics");
pub const PROJECT_GOAL: Text = Text::new("目标", "Goal");
pub const PROJECT_GOAL_HINT: Text = Text::new(
    "项目里每次运行都会读到",
    "Every run in the project reads it",
);
pub const PROJECT_COLOR: Text = Text::new("颜色", "Color");
pub const PROJECT_CODE: Text = Text::new("代码", "Code");
pub const REPOS: Text = Text::new("仓库", "Repositories");
pub const REPOS_HINT: Text = Text::new("每行一个 owner/name", "One owner/name per line");
pub const CHECKS: Text = Text::new("检查命令", "Checks");
pub const CHECKS_HINT: Text = Text::new(
    "每行一条，全部通过才开 PR",
    "One command per line; a PR opens only when all pass",
);
pub const FOLDERS: Text = Text::new("本机目录", "Local folders");
pub const FOLDERS_HINT: Text = Text::new(
    "每行一个 机器名=路径，没有仓库时在这里干活",
    "One machine=path per line; where to work without a repository",
);
pub const PROJECT_WORK: Text = Text::new("运行", "Runs");
pub const PROJECT_MEMBER: Text = Text::new("默认成员", "Default member");
pub const PROJECT_MEMBER_HINT: Text =
    Text::new("任务没指定成员时交给他", "Takes tasks that name no member");
pub const PROJECT_MEMBER_DEFAULT: Text = Text::new("不指定", "None");
pub const PROJECT_RUNTIMES_HINT: Text = Text::new(
    "排在成员自己的顺序前面",
    "Tried before the member's own order",
);
pub const PROJECT_PARALLEL: Text = Text::new("并行上限", "Parallel limit");
pub const PROJECT_PARALLEL_HINT: Text = Text::new(
    "这个项目同时运行的 agent 数",
    "Agents running at once in this project",
);
pub const NO_LIMIT: Text = Text::new("不限", "No limit");
pub const PROJECT_WEBHOOK_HINT: Text = Text::new(
    "仓库里的事件自动开任务",
    "Open tasks from repository events",
);
pub const PROJECT_WEBHOOK: Text = Text::new("接收仓库事件", "Receive repository events");
pub const PROJECT_EVENTS: Text = Text::new("事件", "Events");
pub const EVENT_ISSUES: Text = Text::new("新 issue", "New issues");
pub const EVENT_REVIEWS: Text = Text::new("审查 PR", "Review PRs");
pub const EVENT_FOLLOW_UPS: Text = Text::new("跟进评论", "Follow up on comments");
pub const EVENT_CI: Text = Text::new("CI 失败", "CI failures");
pub const LABELS: Text = Text::new("只处理这些标签", "Only these labels");
pub const LABELS_HINT: Text =
    Text::new("每行一个，留空处理全部", "One per line; empty handles all");
pub const PUBLIC: Text = Text::new("外部用户的事件", "Events from outside users");
pub const PUBLIC_HINT: Text = Text::new(
    "没有写权限的人发起的 issue 和 PR",
    "Issues and PRs from people without write access",
);
pub const PUBLIC_IGNORE: Text = Text::new("忽略", "Ignore");
pub const PUBLIC_PROPOSE: Text = Text::new("先问我", "Ask me first");
pub const PUBLIC_RUN: Text = Text::new("直接做", "Just do it");
pub const PROJECT_OWN_REST: Text = Text::new("单独设置休息时间", "Own rest hours");
pub const PROJECT_OWN_REST_HINT: Text = Text::new("关掉时跟随团队", "Off: follows the team");
pub const PROJECT_END: Text = Text::new("归档和删除", "Archive and delete");
pub const PROJECT_ARCHIVED: Text = Text::new("归档", "Archived");
pub const PROJECT_ARCHIVED_HINT: Text = Text::new(
    "从侧栏隐藏，不再开始任务",
    "Hidden from the sidebar; no new tasks start",
);
pub const DELETE_PROJECT: Text = Text::new("删除项目", "Delete project");
pub const NO_PROJECT: Text = Text::new("没有这个项目", "No such project");
pub const NO_PROJECT_HINT: Text = Text::new(
    "它可能已经删掉了，从侧栏选别的项目",
    "It may have been deleted; pick another in the sidebar",
);

pub fn repository_invalid(repo: &str) -> String {
    say!("{repo} 不是 owner/name", "{repo} is not owner/name")
}

pub fn repository_taken(repo: &str, project: &str) -> String {
    say!(
        "{repo} 已经属于项目「{project}」",
        "{repo} already belongs to project \"{project}\""
    )
}

pub fn machines(names: &str) -> String {
    say!("现有机器：{names}", "Machines: {names}")
}

pub fn color_of(number: usize) -> String {
    say!("颜色 {number}", "Color {number}")
}

pub fn project_delete_body(name: &str) -> String {
    say!(
        "项目「{name}」和它的设置会删除，仓库和机器上的目录不受影响",
        "Project \"{name}\" and its settings are deleted. Repositories and folders on machines stay"
    )
}

pub fn project_busy(open: usize) -> String {
    let s = plural(open);
    say!(
        "还有 {open} 个任务没结束，结束或取消后才能删除",
        "{open} unfinished task{s}; finish or cancel before deleting"
    )
}

pub const HOST_PRIMARY: Text = Text::new("主机", "Primary");
pub const HOST_ONLINE: Text = Text::new("在线", "Online");
pub const HOST_LATE: Text = Text::new("心跳延迟", "Heartbeat late");
pub const HOST_OWNER_ACTIVE: Text = Text::new("在线，有人在用", "Online, in use");
pub const HOST_TASKS: Text = Text::new("任务", "Tasks");
pub const HOST_CPU: Text = Text::new("CPU", "CPU");
pub const HOST_MEMORY: Text = Text::new("空闲内存", "Free memory");
pub const HOST_DISK: Text = Text::new("磁盘剩余", "Free disk");
pub const HOST_IDLE: Text = Text::new("没有任务在跑", "No tasks running");
pub const HOST_NO_RUNTIME: Text = Text::new("没装 runtime", "No runtime installed");
pub const HOST_NO_ACCOUNT: Text = Text::new("没有账号记录", "No account records");
pub const HOST_ADD: Text = Text::new("添加机器", "Add machine");
pub const HOST_ADD_HINT: Text = Text::new(
    "装好 niumad 后在那台机器的终端里运行",
    "Install niumad, then run this in that machine's terminal",
);
pub const HOST_JOIN_STEP: Text = Text::new(
    "加入团队，按提示输入邮箱和验证码",
    "Join the team, entering your email and the code",
);
pub const HOST_SERVICE_STEP: Text = Text::new(
    "装成系统服务，开机自动运行",
    "Install as a system service that starts on boot",
);
pub const HOST_JOIN_NO_HUB: Text = Text::new(
    "连上 hub 后这里显示加入命令",
    "The join command appears once the hub is connected",
);

pub const HOST_UPDATE: Text = Text::new("更新", "Update");
pub const HOST_RESTART: Text = Text::new("重启", "Restart");
pub const HOST_UPDATING: Text = Text::new("正在下载新版本", "Downloading the new version");
pub const HOST_RESTARTING: Text = Text::new("正在重启", "Restarting");
pub const HOST_DEPLOYING: Text = Text::new("正在更新 Worker", "Updating the Worker");
pub const HOST_BUSY: Text = Text::new(
    "这台机器正在更新或重启",
    "This machine is already updating or restarting",
);
pub const HOST_NO_UPKEEP: Text = Text::new(
    "不支持远程更新，先在这台机器上手动更新一次",
    "Can't be updated from here; update it by hand once",
);

pub fn host_deploy_failed(why: &str) -> String {
    say!(
        "Worker 没有更新：{why}。在这台机器上运行 niumad cloud deploy",
        "The Worker was not updated: {why}. Run niumad cloud deploy on this machine"
    )
}

pub fn host_update_to(host: &str, version: &str) -> String {
    say!(
        "把 {host} 更新到 {version}？",
        "Update {host} to {version}?"
    )
}

pub fn host_restart(host: &str) -> String {
    say!("重启 {host} 上的 niumad？", "Restart niumad on {host}?")
}

/// What a restart does to the tasks of a machine.
pub fn host_interrupts(running: usize, resting: bool) -> String {
    if running == 0 {
        return say!(
            "现在没有任务在跑，等待中的任务不受影响。",
            "Nothing runs on it now, and waiting tasks are not affected."
        );
    }
    let s = plural(running);
    if resting {
        say!(
            "{running} 个运行中的任务会暂停，休息结束后在原来的 session 里接着做。等待中的任务不受影响。",
            "{running} running task{s} will pause and go on in the same session after the rest. Waiting tasks are not affected."
        )
    } else {
        say!(
            "{running} 个运行中的任务会暂停，重启后在原来的 session 里接着做。等待中的任务不受影响。",
            "{running} running task{s} will pause and go on in the same session after the restart. Waiting tasks are not affected."
        )
    }
}

pub fn host_offline(seen: &str) -> String {
    say!("离线，最后在线 {seen}", "Offline, last seen {seen}")
}

pub fn runtime_on_host(name: &str, protocol: Option<u16>, version: Option<&str>) -> String {
    let mut line = name.to_owned();
    if let Some(protocol) = protocol {
        line = format!("{line} · ACP v{protocol}");
    }
    if let Some(version) = version {
        line = format!("{line} · {version}");
    }
    line
}

// 团队聊天，总览和项目的几种视图，看板
pub const TEAM_CHAT: Text = Text::new("团队聊天", "Team chat");
pub const TEAM_CHAT_ABOUT: Text = Text::new(
    "和整个团队聊不属于某个项目的事",
    "Talk to the whole team about things outside any project",
);
pub const VIEW_INBOX: Text = Text::new("收件箱", "Inbox");
pub const VIEW_CHAT: Text = Text::new("聊天", "Chat");
pub const VIEW_BOARD: Text = Text::new("看板", "Board");
pub const VIEW_LIST: Text = Text::new("列表", "List");
pub const JUST_ENDED: Text = Text::new("刚结束", "Just ended");
pub const BOARD_QUEUED: Text = Text::new("排队", "Queued");
pub const BOARD_ENDED: Text = Text::new("已结束", "Ended");
pub const BOARD_EMPTY: Text = Text::new("没有任务", "No tasks");
pub const BOARD_SEE_ALL: Text = Text::new("在列表里看全部", "See all in the list");
pub const BOARD_BY_STATUS: Text = Text::new("按状态", "By status");
pub const BOARD_BY_PROJECT: Text = Text::new("按项目", "By project");

pub fn moved_to(project: &str) -> String {
    say!("已移到 {project}", "Moved to {project}")
}
