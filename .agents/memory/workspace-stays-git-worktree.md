---
area: daemon
type: decision
status: active
summary: 任务工作目录继续用 git worktree / clone,不换 ovnfs;依据是 zero-pc 实测
created: 2026-12-31
verified: 2026-12-31
anchors:
  - crates/niumad/src/run/workspace.rs#"worktree"
  - crates/niumad/src/resources.rs#fn remove_work
---
任务的工作目录用 git worktree(项目有本机文件夹)或 clone,不用 ovnfs。

**Why**:zero-pc(btrfs,fluxdown 7012 个文件)实测:
- 创建:worktree 约 0.6 s,ovnfs 0.2–0.8 s,差距相对一次运行可忽略。
- 首次编译(依赖已有缓存):worktree 19 s,ovnfs 68 s。写 5000 个小文件:0.15 s 对 0.73 s。
- ovnfs 占用少(worktree 每个约 160 MB),但多一个常驻守护进程和 FUSE 挂载,守护进程停了所有任务目录都不可用。
- macOS 上 ovnfs 走 NFS,Bun 的 `cpSync` 报 `ENOTSUP`,`e2e/run.ts` 跑不起来。

占用问题靠按时清理解决,不靠换工具。

**How to apply**:再提换工具时先看这些数字;ovnfs 的 Linux 编译速度接近原生,或单个仓库的 checkout 大到创建很慢时才重新评估。
