# easyflow

把光标推到屏幕边缘，罗技 Easy-Switch 鼠标/键盘就切到另一台电脑。**不需要 Logi Options+**，约 4 MB，Windows / macOS 双击即用。

> Edge-triggered Easy-Switch host switching for Logitech devices. No Logi Options+, ~4 MB. Windows & macOS.

## 原理

轮询光标，贴边后向设备发送 HID++ 2.0 `ChangeHost`（`0x1814`）。**不转发键鼠输入**；可选的局域网功能（默认关）：在线检查、剪切板同步。

## 设备

支持带 Easy-Switch 的罗技多通道设备（蓝牙 / Bolt / Unifying）。已测 MX Anywhere 3S；`easyflow list` 能列出即可用。

## 安装

[Releases](../../releases) 下载解压：

- Windows：`easyflow-x86_64-pc-windows-msvc.zip`
- macOS：`easyflow-aarch64-apple-darwin.zip` / `easyflow-x86_64-apple-darwin.zip`

或 `cargo build --release`。无签名：Windows 选「仍要运行」；macOS 拖到「应用程序」后执行 `xattr -cr /Applications/easyflow.app`。

**macOS 需「输入监控」权限**（系统设置 → 隐私与安全性），否则扫不到设备。临时签名下**每次升级后需重新勾选**。

## 快速开始

1. 鼠标在各电脑上配对到**不同通道**（如 Win=1，Mac=2）。
2. 每台电脑双击运行（鼠标要连在本机）。按向导选对面在屏幕哪一边；之后托盘 / 菜单栏常驻，可「设置…」「剪切板历史…」。
3. 光标贴边约 0.25 秒即可切换。

也可 `easyflow settings` / `easyflow setup`。macOS 配置在 `~/.config/easyflow.toml`。

## 配置

每台一份 `easyflow.toml`（程序旁，或 `~/.config`，或 `-c`）：

```toml
# 本机在左（通道 1）、对面在右（通道 2）时，本机写：
[edges]
right = 2
```

更多选项见 [`easyflow.example.toml`](easyflow.example.toml)。改文件或点设置里「保存」后约 1～2 秒生效。

## 局域网功能（默认关）

两边都要开，且同一局域网。公司网建议填相同 `peer_group`（标签，非密码），或 `peer_hosts = ["对方IP"]`。内容**不加密**。Windows / macOS 可能弹防火墙或「本地网络」授权。

**在线检查**（`peer_check`）：切换前用心跳确认对面醒着；可选强制切换。只开一边会把对面当离线。

**剪切板历史**：托盘随时可开，记本机复制（约 40 条，退出清空）。图片可点缩略图预览放大。

**同步剪切板**（`clipboard_sync`）：贴边时发文字/图片（TCP 47654，约 8 MB）；两边都要开。

设置里填相同**分组名**，点「查找设备」限时广播找同组电脑；找到后平时只往这些地址发，不再广播。

访客网若开了 AP 隔离，局域网直连会失败。可另外部署 [`relay/`](relay/README.md) 独立中转（只绑服务器本机），客户端用 SSH 隧道；`clip_relay_ssh` / `clip_relay_token` 只写本机配置。直连成功时仍走局域网。

## macOS 滚轮

可选只反转**鼠标滚轮**（触控板不变）：设置里勾选，或 `reverse_mouse_scroll = true`。需「辅助功能」权限。勿与 Mos 等同时开。

## 命令

```text
easyflow                     向导 + 托盘 / 菜单栏
easyflow settings            设置窗口
easyflow setup               命令行向导
easyflow list / switch <n>   列出设备 / 立即切通道
easyflow watch [--hidden]    命令行贴边监听
easyflow install / uninstall 开机自启
```

`-v` 输出 HID++ 细节。

## 注意

- 每台电脑都要运行；多屏只认桌面最外缘；触发后需先离开边缘再触发。
- 与 Flow 不同：光标不衔接；剪切板同步需两边都开。
- Windows 图形子系统下，终端里 `list` 等输出可能晚一拍。

## 声明

个人项目，与罗技无关。商标归各自所有者。HID++ 参考如 [Solaar](https://github.com/pwr-Solaar/Solaar)。风险自负。

## 许可证

[MIT](LICENSE)
