bin := "target/debug/niuma"
socket := "/tmp/niuma.sock"

# 列出所有命令
default:
    @just --list

# 编译并打开窗口;加 --demo 用演示数据,不需要后端
run *args:
    cargo run -- {{ args }}

# 在前台运行后台程序
daemon *args:
    cargo run -p niumad -- {{ args }}

# 打开可热更新 CSS 的窗口,改完样式后在另一个终端执行 just css
dev:
    cargo build
    {{ bin }} --control {{ socket }}

# 把改过的 CSS 应用到 just dev 打开的窗口
css:
    {{ bin }} ctl --control {{ socket }} css reload

# 运行全部单元测试
test *args:
    cargo test --workspace {{ args }}
    cd cloud && bun test

# 端到端测试:真实的 Worker 和 niumad,加上说 ACP v1/v2 的假 agent
e2e *args:
    cargo build -p niumad -p niuma-acp --bins
    bun e2e/run.ts {{ args }}

# 按 goldens/ 里的脚本截图,输出到 target/shots
shot *args:
    cargo run -- shot --theme both {{ args }}

# 格式化代码
fmt:
    cargo fmt --all

# 检查格式和 lint
check:
    cargo fmt --all --check
    cargo clippy --workspace --all-targets -- -D warnings
    cd cloud && bunx tsc --noEmit -p .

# 编译 release 版本
build:
    cargo build --release

# 打包 macOS .app,输出到 target/bundle
[macos]
bundle:
    cargo run --release -- bundle
