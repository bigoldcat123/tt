#!/bin/sh
set -eu

fail() {
    printf '%s\n' "$*" >&2
    exit 1
}

case "${1:-}" in
    -h|--help) echo '用法：TT_INSTALL_DIR=~/.local/bin ./install.sh [v0.1.0]'; exit 0 ;;
esac
[ "$#" -le 1 ] || fail '用法：./install.sh [版本标签]'
releases=https://github.com/bigoldcat123/tt/releases
dest=${TT_INSTALL_DIR:-"$HOME/.local/bin"}
case "$(uname -s)-$(uname -m)" in
    Darwin-arm64) target=aarch64-apple-darwin ;;
    Linux-x86_64) target=x86_64-unknown-linux-gnu ;;
    Linux-aarch64|Linux-arm64) target=aarch64-unknown-linux-gnu ;;
    *) fail '仅提供 macOS Apple Silicon 和 Linux x86_64、ARM64 安装包。' ;;
esac
command -v curl >/dev/null || fail '请先安装 curl。'
tag=${1:-}
if [ -z "$tag" ]; then
    url=$(curl -fsSL --proto '=https' -o /dev/null -w '%{url_effective}' "$releases/latest")
    tag=${url##*/}
fi
case "$tag" in
    *[!v0-9.]*) fail '版本格式应为 v0.1.0' ;;
esac
printf '%s\n' "$tag" | grep -Eq '^v[0-9]+\.[0-9]+\.[0-9]+$' || fail '版本格式应为 v0.1.0'
if [ "$target" = aarch64-unknown-linux-gnu ] && [ "$tag" = v0.1.0 ]; then
    fail 'v0.1.0 未提供 Linux ARM64 安装包，请使用后续版本或从源码构建。'
fi
archive=tt-$target.tar.gz
tmp=$(mktemp -d)
stage=''
cleanup() {
    rm -rf "$tmp"
    if [ -n "$stage" ]; then rm -f "$stage"; fi
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM

for asset in SHA256SUMS "$archive"; do
    curl -fsSL --proto '=https' --retry 3 -o "$tmp/$asset" "$releases/download/$tag/$asset"
done
(
    cd "$tmp"
    expected=$(awk -v file="$archive" '$2 == file {print $1}' SHA256SUMS)
    if command -v sha256sum >/dev/null; then
        hash=$(sha256sum "$archive")
    else
        hash=$(shasum -a 256 "$archive")
    fi
    [ "${hash%% *}" = "$expected" ] || fail 'SHA256 校验失败，已取消安装。'
    tar -xzf "$archive" tt
    ./tt --help >/dev/null
)
mkdir -p "$dest"
[ ! -d "$dest/tt" ] || fail "$dest/tt 是目录，无法安装。"
stage=$(mktemp "$dest/.tt.XXXXXX")
install -m 755 "$tmp/tt" "$stage"
mv -f "$stage" "$dest/tt"
stage=''
echo "已安装 tt $tag 到 $dest/tt"
case ":$PATH:" in
    *":$dest:"*) ;;
    *) echo "请将 $dest 加入 PATH。" ;;
esac
