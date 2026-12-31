# 项目记忆:daemon

<!-- 生成文件,勿手改:node .agents/skills/project-memory/scripts/memory.mjs index。写入协议:.agents/skills/project-memory/SKILL.md -->

niumad:任务运行、工作目录、机器资源与清理。正文在 `.agents/memory/<id>.md`。
类型:decision 取舍理由 · gotcha 非显然坑 · preference 用户偏好/纠正 · reference 仓外资源位置 · context 进行中约束。

## decision

- `workspace-stays-git-worktree` — 任务工作目录继续用 git worktree / clone,不换 ovnfs;依据是 zero-pc 实测
