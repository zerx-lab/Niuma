<div align="center">

<h1>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/logo/logo-dark.svg">
    <img src="assets/logo/logo.svg" alt="Niuma" height="88">
  </picture>
</h1>

**在你自己的机器上运行一支 AI 团队**

你派活、拍板、看进度，其余的它们自己往前推进。

[![License](https://img.shields.io/badge/license-AGPL--3.0-2563eb?style=flat-square)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-2024-2563eb?style=flat-square&logo=rust&logoColor=white)](Cargo.toml)
[![ACP](https://img.shields.io/badge/ACP-v1%20%7C%20v2-2563eb?style=flat-square)](https://agentclientprotocol.com)

[特性](#特性) · [快速开始](#快速开始) · [工作原理](#工作原理) · [权限与安全](#权限与安全) · [开发](#开发)

<br>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/overview-dark.webp">
  <img src="docs/images/overview.webp" alt="总览：等你处理的决策卡片" width="900">
</picture>

</div>

<br>

Niuma 把任务交给 Claude Code、Codex、omp 等 agent 去做，需要你决定时发一张卡片。任务、记忆和决策都是 `~/.niuma/data` 里的 Markdown 和 JSON 文件，可以直接看和改。

## 特性

- **任意 ACP agent**：通过 [Agent Client Protocol](https://agentclientprotocol.com) 驱动，v1 和 v2 自动协商。内置 12 种，其他的填一条启动命令就能用。
- **按项目分组**：任务、卡片、对话、报告和例行任务各归各的项目，互不混杂。
- **自定义流程**：脚本查找要做的事，每件开一个任务，合并、关闭这类操作由脚本里的规则把关，见 [流程](docs/architecture.md#flows)。
- **webhook 触发**：GitHub 和 Forgejo 的 issue、PR、评论、CI 失败会变成任务，或续上原来的任务；也支持通用 webhook。
- **休息时间**：休息时不启动新任务、不发通知，结束后发一份汇总。你自己发的紧急任务照常执行。
- **多台机器**：一台主机，可以再加任意多台。机器不需要开放端口。
- **原生桌面 app**：用 Rust 和 [Brayer](https://github.com/zerx-lab/brayer) 编写，支持中文和英文、浅色和深色。

<table>
  <tr>
    <td width="50%">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="docs/images/board-dark.webp">
        <img src="docs/images/board.webp" alt="看板：按状态分列的任务">
      </picture>
    </td>
    <td width="50%">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="docs/images/task-dark.webp">
        <img src="docs/images/task.webp" alt="任务页：运行中的任务和会话记录">
      </picture>
    </td>
  </tr>
  <tr>
    <td align="center"><sub><b>看板</b> · 按状态或按项目分列</sub></td>
    <td align="center"><sub><b>任务</b> · 实时查看 agent 的每一步</sub></td>
  </tr>
</table>

<details>
<summary>内置的 agent</summary>
<br>

Claude Code · Codex · Oh My Pi (omp) · Gemini CLI · OpenCode · GitHub Copilot · Qwen Code · Kimi Code · goose · Cursor · Mistral Vibe · Amp

</details>

## 快速开始

**准备**：[Rust](https://rustup.rs) 工具链、[Bun](https://bun.sh)、[just](https://just.systems)、一个 Cloudflare 账号，以及至少一个已登录的 agent CLI。处理 GitHub 仓库还需要登录 `gh`：`gh auth login -s workflow`，没有 `workflow` 权限就推送不了 CI 配置的改动。

```sh
git clone https://github.com/zerx-lab/Niuma.git
cd Niuma

./install.sh     # 把 niumad 装到 ~/.local/bin
niumad init      # 部署 Worker，写好初始文件，可选装成开机自启的服务
just run         # 打开 app，在主机上会自动登录
```

只想先看看界面？运行 `just run --demo`，用演示数据打开，不需要后端。

app 也有现成的安装包，在 [Releases](https://github.com/zerx-lab/Niuma/releases) 下载：macOS（`.dmg`）、Linux（`.deb`、`.rpm`、`.tar.gz`）和 Android（arm64 的 `.apk`）。

| 接下来 | 命令 |
|---|---|
| 接收 GitHub 事件 | `niumad project add 我的项目 --repo owner/repo`<br>`niumad webhook setup owner/repo` |
| 再加一台机器 | `niumad join https://niuma.<你的账号>.workers.dev` |
| 在其他设备上登录 app | `niumad login` 生成一次性验证码 |
| 用邮件收验证码 | `niumad cloud deploy --mail-from niuma@<你的域名>`，域名要在 Cloudflare 开启 Email Routing，登录邮箱要是已验证的目标地址；也可以用 `--smtp` |
| 更新 niumad | 在 app 的“机器”页点“更新”，或在那台机器上运行 `niumad update` |
| 更新 Worker | 主机更新后自动部署；失败时“机器”页会说明原因，在主机上运行 `niumad cloud deploy` |
| 让其他 agent 通过 MCP 查看和沟通任务 | `niumad guest add codex --allow steps,talk`，按输出的地址和 token 配置，见[外部 agent](docs/architecture.md#guests) |
| 排查问题 | `niumad doctor` 逐项检查并说明怎么修 |

更新和重启不会丢任务：运行中的任务先放回队列，重启后在原来的 session 里接着做；等待中的任务不受影响。

## 工作原理

```mermaid
flowchart LR
    app["niuma<br>桌面 app"] <--> hub
    forge["GitHub · Forgejo<br>其他服务"] -- webhook --> hub
    hub["Cloudflare Worker<br>你自己的账号"] <--> primary["niumad<br>主机"]
    hub <--> workers["niumad<br>其他机器"]
    primary -- ACP --> agents["Claude Code · Codex · omp · …"]
    workers -- ACP --> agents
```

| 部分 | 作用 |
|---|---|
| `niuma` | 桌面 app |
| `niumad` | 后台程序：调度、运行 agent、处理 webhook |
| `cloud/` | Worker：同步文件、转发消息、接收 webhook，免费额度够用 |

详细设计见 [架构](docs/architecture.md)、[后台程序](docs/daemon.md) 和 [界面](docs/ui.md)。

## 权限与安全

- **自主程度分三级**：起步（不是你派的活都要先批准）、协助（有先例的问题由裁判代答）、自主。
- **陌生人的 issue** 默认只变成待批准的任务。批准之前，agent 看不到你的记忆和密钥，也不能推送。
- **外部 agent** 用单独的 token 连接，默认只能查看。它提的任务要你批准才开始；它可以回答决策卡，但不能代你同意合并、发布等操作。
- **高风险操作**（推送默认分支、强推、合并、发布、删除）会被拦下并变成一张卡片，你同意后只对那个任务放行。

> [!WARNING]
> 拦截能防住误操作，但不是沙箱：agent 仍以你的用户身份运行。

## 开发

```sh
just run --demo  # 用演示数据打开 app
just test        # 全部单元测试
just e2e         # 真实的 Worker、niumad 和假 agent 跑一遍主要流程
just shot        # 按 goldens/ 截图，浅色和深色各一套
just check       # 格式、clippy、类型检查
```

### 发布

1. 改 `Cargo.toml` 里的 `version`，提交并推送。
2. 推送同名 tag，例如 `git tag v0.1.0 && git push origin v0.1.0`。[Release workflow](.github/workflows/release.yml) 会构建全部安装包，放进一个草稿 Release。
3. 检查草稿，然后发布。

只想试打包，不发布：`gh workflow run release.yml`，安装包在这次运行的 artifacts 里。在本机打包用 `just dmg`、`just packages`（Linux）和 `just apk`。

## 致谢

思路来自 [Noop](https://github.com/huacnlee/noop) 和 [roboomp](https://github.com/stencil-hq/roboomp)，部分代码移植自这两个项目和 [Tern](https://github.com/zerx-lab/tern)，详见 [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md)。

## 许可

[GNU AGPL v3.0](LICENSE)。修改后分发，或作为网络服务提供给他人使用时，需要以同样的许可公开源码。
