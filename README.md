# easyflow

把光标推到屏幕边缘，罗技 Easy-Switch 鼠标/键盘就自动切到另一台电脑。**不需要 Logi Options+**，单个可执行文件，约 300 KB，Windows 和 macOS 都是双击即可使用。

> A tiny edge-triggered host switcher for Logitech Easy-Switch devices (MX Anywhere / MX Master / MX Keys ...). Push the cursor against a screen edge and your mouse/keyboard jumps to the next computer. No Logi Options+, a single ~300 KB binary. Windows & macOS.

## 原理

罗技鼠标底部的 Easy-Switch 按钮，本质是一条 HID++ 2.0 的 `ChangeHost`（feature `0x1814`）命令。easyflow 轮询光标位置，贴住屏幕边缘一小会儿后，直接给设备发这条命令，让它切到你指定的通道。

和罗技 Flow 不同：**不转发输入**，鼠标始终通过自己的蓝牙/接收器连着当前那台电脑。唯一的网络行为是切换前的“对方是否在线”检查（局域网心跳，可关闭），见下文。

## 支持的设备

支持 HID++ 2.0 `ChangeHost` 的罗技多通道设备，蓝牙或 Logi Bolt / Unifying 接收器均可。已实测 MX Anywhere 3S（蓝牙）；MX Master、MX Keys 等理论可用。运行 `easyflow list` 能列出你的设备就说明可用。

## 安装

到 [Releases](../../releases) 下载压缩包，解压即用：

- Windows：`easyflow-x86_64-pc-windows-msvc.zip`
- macOS：`easyflow-aarch64-apple-darwin.zip`（Apple 芯片）/ `easyflow-x86_64-apple-darwin.zip`（Intel）

或自己编译（需要 [Rust](https://rustup.rs)）：`cargo build --release`。

没有数字签名，首次运行会被拦：Windows 点“更多信息 → 仍要运行”；macOS 把 `easyflow.app` 拖进“应用程序”，终端执行 `xattr -cr /Applications/easyflow.app` 后再打开。

**macOS 必须授予“输入监控”权限，否则扫不到设备**：首次运行点“允许”，或到 系统设置 → 隐私与安全性 → 输入监控 里勾选 easyflow。缺权限时菜单栏图标会变成 ⚠️，点开菜单里的提示项可直接跳到设置页。因为只做了临时签名，**每次升级 easyflow 后，系统都会让授权失效，需要重新勾选**。

## 快速开始

1. 先把鼠标分别配对到每台电脑的**不同通道**，例如 Windows 通道 1，Mac 通道 2。
2. 在每台电脑上**双击** `easyflow.exe` / `easyflow.app`（设置时鼠标要连在这台电脑上）。向导会自动读出“这台电脑是通道几”，你只需选“其他通道的电脑在屏幕的哪一边”。之后 easyflow 常驻托盘（Windows）/ 菜单栏（macOS），菜单里可以暂停、重新配置、开机自启、退出；更细的选项（在线检查、分组名 / 对方地址、打开配置文件、重新加载配置）在 Windows 托盘的“高级设置”子菜单里，macOS 则直接在菜单栏菜单中。
3. 把光标推到对应的屏幕边缘，停留约 0.25 秒，鼠标就会切过去。

不想用图形界面可以用 `easyflow setup`。macOS 的配置保存在 `~/.config/easyflow.toml`。

## 配置

`easyflow.toml` 放在程序旁边（或 `~/.config/easyflow.toml`，或用 `-c` 指定），每台电脑各一份，内容是“这台电脑的某一侧外面是哪个通道”：

```toml
# Windows 在左（通道 1），macOS 在右（通道 2）。Windows 这台写：
[edges]
right = 2

# macOS 这台写：
# [edges]
# left = 1
```

全部可选项（贴边时长、设备过滤、心跳、分组等）和说明见 [`easyflow.example.toml`](easyflow.example.toml)。

## 睡眠 / 关机保护

设备不知道对面电脑是不是醒着：鼠标一旦切到睡眠或关机的电脑，就停在那个通道上，只能按鼠标底部的按钮切回来。

**这个保护默认是关闭的**：默认不占用任何端口、不向网络发任何包。想要的话，在托盘 / 菜单栏菜单里勾选“检查对方是否在线（睡眠 / 关机保护）”（或在配置里写 `peer_check = true`），**并且在每台电脑上都这样设置**。开启后，每台电脑的 easyflow 会每 2 秒在局域网发一个很小的 UDP 心跳（端口 47653，只含“分组名 + 我是通道 N”，不含任何输入内容），切换前检查目标通道的电脑最近有没有报过平安：

- **没有** → 一律不切，并弹出提示。
- 如果你更想“照常切换”，可以保持勾选“对方没响应时，按住边缘强制切换”（配置里是 `force_switch`，默认开启）：对方没响应时照样切，想多一道确认可设 `force_hold_ms`，多贴边几百毫秒才切。注意：`force_switch` 开着、`force_hold_ms` 为 0 时，检查结果不影响切换，此时开启在线检查没有实际作用。
- 关闭在线检查（`peer_check = false`，默认）会立即停止心跳并释放端口。

注意：

- **所有电脑要同时开启。** 只在一台上开，另一台不发心跳，会被当成没响应。
- **两台电脑都要用支持心跳的版本**，且在同一个局域网。
- **公司 / 共用网络**：默认是广播，同网段也在用 easyflow 的同事会和你串线。两台电脑写同一个 `peer_group = "自己取的名字"`（只是标签，不是密码），或用 `peer_hosts = ["对方IP"]` 让心跳只发给对方、不再广播。**设置方法**：Windows 托盘右键 → 高级设置 → “分组名 / 对方地址…”，在弹出的窗口里填写即可，保存后立刻生效；macOS 菜单栏 → “打开配置文件”，改完保存再点“重新加载配置”（两个平台都有这两项，直接改配置文件同样可以）。Wi‑Fi 客户端隔离或防火墙封了 UDP 47653 时心跳会失败，需要放行或关闭检查。
- 开启在线检查后，Windows 首次可能弹防火墙提示（选“专用网络”）；macOS 可能弹“本地网络”授权，需要允许。默认关闭时不会出现这些提示。

## macOS：反转滚轮方向

macOS 的“自然滚动”让鼠标滚轮和触控板方向一致，而 Windows 滚轮方向相反。easyflow 可以**只反转鼠标滚轮**（触控板和 Magic Mouse 不受影响，只反转垂直方向）：向导里会问一句，也可以随时在菜单里勾选“反转滚轮方向”，或配置 `reverse_mouse_scroll = true`。需要在 系统设置 → 隐私与安全性 → 辅助功能 里允许 easyflow，授权后自动生效。如果同时开着 Mos、Scroll Reverser 等软件，请关掉其一，否则会反转两次。

## 命令

```text
easyflow                       双击即可（向导 + 托盘 / 菜单栏图标）
easyflow setup                 命令行向导
easyflow list                  列出支持 Easy-Switch 的设备和当前通道
easyflow switch <通道>          立即把设备切到指定通道
easyflow watch [--hidden]      命令行监听光标，贴边切换
easyflow install / uninstall   开机自启 / 取消
```

加 `-v` 可看详细的 HID++ 收发数据，用于排查。

## 注意事项

- 每台电脑都要运行 easyflow：切换命令只能由设备当前连着的那台电脑发出。
- 触发一次后光标必须先离开边缘才会再次触发，避免切回来时立刻又被切走。
- 和 Flow 的差别：光标位置不会无缝衔接，剪贴板也不同步。
- 多显示器时只有整个桌面最外侧的边缘有效。
- Windows 在终端里运行 `easyflow list` 等命令时，输出可能出现在下一个提示符之后（程序是图形子系统），属正常现象。

## 声明

这是独立的个人项目，与罗技（Logitech）没有任何关联，也未获其认可。Logitech、Logi、MX 等是其各自所有者的商标。HID++ 协议的相关知识来自社区公开资料，例如 [Solaar](https://github.com/pwr-Solaar/Solaar)。使用风险自负。

## 许可证

[MIT](LICENSE)
