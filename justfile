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

# 改过 assets/logo 里的 app-icon*.svg 后重新生成 assets/icon;需要 resvg 和 ImageMagick
[macos]
icon:
    #!/usr/bin/env bash
    set -euo pipefail
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    mkdir -p assets/icon/png "$tmp/niuma.iconset"
    render() { resvg -w "$2" -h "$2" "assets/logo/$1.svg" "$3"; }
    # 透明底;小尺寸用对齐像素网格的版本,16 和 24 的倍数各一份
    transparent() {
        local src=app-icon
        if (($1 <= 96 && $1 % 24 == 0)); then src=app-icon-24
        elif (($1 <= 80)); then src=app-icon-16; fi
        render $src "$1" "$2"
    }
    # macOS 26 起会给没有底板的图标加灰底,所以只有 macOS 带底板。
    # 不放 32 px 及以下的图:实测放了也会被加灰底,不放则由系统缩小大图
    for name in 32x32@2x:64 128x128:128 128x128@2x:256 256x256:256 256x256@2x:512 512x512:512 512x512@2x:1024; do
        render app-icon-macos "${name#*:}" "$tmp/niuma.iconset/icon_${name%:*}.png"
    done
    iconutil -c icns "$tmp/niuma.iconset" -o assets/icon/niuma.icns
    # Linux 的 hicolor 主题
    for px in 16 32 48 64 128 256 512 1024; do
        transparent $px assets/icon/png/niuma-$px.png
    done
    # Windows 在 100% 到 400% 缩放下用到的全部尺寸
    ico=()
    for px in 16 20 24 30 32 36 40 48 60 64 72 80 96 256; do
        transparent $px "$tmp/$px.png"
        ico+=("$tmp/$px.png")
    done
    magick "${ico[@]}" assets/icon/niuma.ico

# 编译 release 版本
build:
    cargo build --release

# 打包 macOS .app,输出到 target/bundle
[macos]
bundle:
    cargo run --release -- bundle

# 打包并签名 DMG(arm64 或 x64),输出到 target/dist;设了 APPLE_API_KEY_PATH 等变量才公证
[macos]
dmg *arch:
    packaging/macos.sh {{ arch }}

# 打包 deb、rpm 和 tar.gz,输出到 target/dist;需要 nfpm
[linux]
packages:
    packaging/linux.sh

# 打包 Android APK,输出到 target/dist;--run 装到已连接的设备并打开
apk *args:
    bun packaging/android.ts {{ args }}
