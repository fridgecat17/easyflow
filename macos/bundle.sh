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
cp "$bin" "$app/Contents/MacOS/easyflow"
# 临时签名：没有开发者账号也能让“输入监控”等权限按 App 记住
codesign --force --deep --sign - "$app"
echo "已生成 $app"
