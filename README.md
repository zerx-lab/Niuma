# Niuma

在你自己的机器上运行一支 AI 团队。你在桌面 app 里派活、拍板、看进度；`niumad` 在后台把任务交给 Claude Code、Codex、omp 等 agent 去做，需要你决定时发一张卡片，其余时间自己往前推进。

思路来自 [Noop](https://github.com/huacnlee/noop) 和 [roboomp](https://github.com/stencil-hq/roboomp)，用 Rust 和 [Brayer](https://github.com/zerx-lab/brayer) 重写，重点解决这几件事：

- **任意 ACP agent**：通过 [Agent Client Protocol](https://agentclientprotocol.com) 驱动 agent，v1 和 v2 都支持，自动协商版本。内置 12 种，其他的填一条启动命令就能用。
- **按项目分组**：任务、卡片、对话、报告、例行任务都属于某个项目，各项目的频道互不混杂。
- **webhook**：GitHub 和 Forgejo 的 issue、PR、评论、CI 失败会变成任务或续上原来的任务；也可以为监控等系统建通用 webhook。
- **休息时间**：休息时不启动新任务、不发通知，正在跑的做完当前这一轮就停，结束后发一份汇总。可以设时段、休息日，项目也可以有自己的时段；你自己发的紧急任务照常执行。

## 组成

| 部分 | 作用 |
|---|---|
| `niuma` | 桌面 app |
| `niumad` | 后台程序：调度、运行 agent、处理 webhook。一台主机，可以再加任意多台机器 |
| `cloud/` | 部署在你自己 Cloudflare 账号里的 Worker：同步文件、转发消息、接收 webhook。免费额度够用，机器不需要开放端口 |

任务、记忆、决策都是 `~/.niuma/data` 里的 Markdown 和 JSON 文件，可以直接看和改。

app 的总览有三种视图：收件箱（等你处理的卡片和正在跑的任务）、看板（按状态或按项目分列，按项目时可以把任务拖到别的项目）、列表（搜索和筛选）。不属于某个项目的对话在“团队聊天”里。界面有中文和英文，在“设置 → 通用”里切换。

## 安装

需要 [Bun](https://bun.sh)、Rust 工具链、一个 Cloudflare 账号，以及至少一个已登录的 agent CLI。处理 GitHub 仓库还需要登录 `gh`。

```sh
./install.sh          # 把 niumad 装到 ~/.local/bin
niumad init           # 部署 Worker，写好初始文件，可选装成开机自启的服务
just run              # 打开 app；在主机上会自动登录
```

在其他设备上登录 app 时，用 `niumad login` 生成一次性验证码。

再加一台机器：

```sh
niumad join https://niuma.<你的账号>.workers.dev
```

接收 GitHub 事件：

```sh
niumad project add 我的项目 --repo owner/repo
niumad webhook setup owner/repo
```

有问题先运行 `niumad doctor`，它会逐项检查并说明怎么修。

## 谁能让团队做什么

- **自主程度**分三级：起步（不是你派的活都要先批准）、协助（有先例的问题由裁判代答）、自主。
- **陌生人的 issue** 默认只变成待批准的任务，批准之前 agent 看不到你的记忆和密钥，也不能推送。每个项目可以改成忽略或直接执行。
- **推送默认分支、强推、合并、发布、删除**会被拦下并变成一张卡片，你同意后只对那个任务放行。拦截发生在 ACP 权限请求和 `git`、`gh` 等命令的包装脚本两处。这能防住误操作，不是沙箱：agent 仍以你的用户身份运行。

## 开发

```sh
just run --demo       # 用演示数据打开 app，不需要后端
just test             # 全部单元测试
just e2e              # 真实的 Worker、niumad 和假 agent 跑一遍主要流程
just shot             # 按 goldens/ 截图，浅色和深色各一套
just check            # 格式、clippy、类型检查
```

设计见 [docs/architecture.md](docs/architecture.md)、[docs/daemon.md](docs/daemon.md) 和 [docs/ui.md](docs/ui.md)。

## 许可

MIT。移植自其他项目的部分见 [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md)。
