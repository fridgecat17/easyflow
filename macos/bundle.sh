#!/bin/sh
# 把编译好的二进制打成 easyflow.app（临时签名）。
# 用法: macos/bundle.sh <二进制路径> <输出目录>   ->   <输出目录>/easyflow.app
set -e
bin="$1"
dest="$2"
here="$(cd "$(dirname "$0")" && pwd)"

app="$dest/easyflow.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS"
cp "$here/Info.plist" "$app/Contents/Info.plist"
# 版本跟 Cargo.toml 走；打 tag 时 Action 会先把 Cargo.toml 改成 tag 号
ver="$(sed -n 's/^version = "\(.*\)"/\1/p' "$here/../Cargo.toml" | head -n 1)"
if [ -n "$ver" ]; then
  tmp="$app/Contents/Info.plist.tmp"
  awk -v ver="$ver" '
    /CFBundleShortVersionString/ { print; getline; sub(/<string>[^<]*<\/string>/, "<string>" ver "</string>"); print; next }
    { print }
  ' "$app/Contents/Info.plist" > "$tmp"
  mv "$tmp" "$app/Contents/Info.plist"
fi
cp "$bin" "$app/Contents/MacOS/easyflow"
# 临时签名：没有开发者账号也能让“输入监控”等权限按 App 记住
codesign --force --deep --sign - "$app"
echo "已生成 $app"
