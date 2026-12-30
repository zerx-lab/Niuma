#!/bin/sh
# Puts `niumad` in ~/.local/bin: built with cargo when this script is in a
# checkout, else the latest release binary for this platform
# (niumad-<target>.tar.gz), else built from the repository with cargo.
set -eu

repo="${NIUMA_REPO:-zerx-lab/Niuma}"
root="$HOME/.local"
bin="$root/bin"

say() {
    printf '%s\n' "$*"
}

fail() {
    printf '安装失败：%s\n' "$*" >&2
    exit 1
}

need_cargo() {
    command -v cargo >/dev/null 2>&1 || fail "$1，也没有 cargo；先装 Rust（rustup）再运行一次"
}

# The release target of this machine; empty when there is none.
target() {
    case "$(uname -s)-$(uname -m)" in
        Darwin-arm64) say aarch64-apple-darwin ;;
        Darwin-x86_64) say x86_64-apple-darwin ;;
        Linux-x86_64) say x86_64-unknown-linux-gnu ;;
        Linux-aarch64 | Linux-arm64) say aarch64-unknown-linux-gnu ;;
    esac
}

# Fails when there is no release for this platform.
download() {
    triple=$(target)
    [ -n "$triple" ] && command -v curl >/dev/null 2>&1 || return 1
    url="https://github.com/$repo/releases/latest/download/niumad-$triple.tar.gz"
    work=$(mktemp -d)
    trap 'rm -rf "$work"' EXIT
    curl -fsSL "$url" -o "$work/niumad.tar.gz" || return 1
    tar -xzf "$work/niumad.tar.gz" -C "$work" niumad || fail "$url 里没有 niumad"
    # Renamed into place, so a running daemon keeps its file. `set -e` does not
    # reach into a function used as a condition.
    mkdir -p "$bin" &&
        cp "$work/niumad" "$bin/.niumad.new" &&
        chmod 755 "$bin/.niumad.new" &&
        mv -f "$bin/.niumad.new" "$bin/niumad" ||
        fail "写不了 $bin"
}

checkout=""
if [ -f "$0" ]; then
    dir=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
    if [ -f "$dir/crates/niumad/Cargo.toml" ]; then
        checkout=$dir
    fi
fi

if [ -n "$checkout" ]; then
    need_cargo "要从源码编译"
    say "从 $checkout 编译 niumad…"
    cargo install --locked --force --path "$checkout/crates/niumad" --root "$root"
elif download; then
    say "下载了最新的发布版本。"
else
    need_cargo "没有适合这台机器的发布版本"
    say "没有适合这台机器的发布版本，从源码编译…"
    cargo install --locked --force --git "https://github.com/$repo" niumad --root "$root"
fi

say "niumad 装到了 $bin/niumad。"
case ":$PATH:" in
    *":$bin:"*) ;;
    *) say "$bin 不在 PATH 里，把它加进 shell 的配置。" ;;
esac
if [ -f "${NIUMA_HOME:-$HOME/.niuma}/niuma.toml" ]; then
    say "已经配过：运行 $bin/niumad service install 换到新版本。"
else
    say "下一步：第一台机器运行 niumad init，其他机器运行 niumad join <Worker 地址>。"
fi
