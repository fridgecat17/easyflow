# easyflow

把光标推到屏幕边缘，罗技 Easy-Switch 鼠标/键盘就自动切到另一台电脑。**不需要 Logi Options+**，单个可执行文件，体积约 300 KB。Windows 上双击即可使用。

> A tiny edge-triggered host switcher for Logitech Easy-Switch devices (MX Anywhere / MX Master / MX Keys ...). Push the cursor against a screen edge and your mouse/keyboard jumps to the next computer. No Logi Options+, no network, a single ~300 KB binary. Windows & macOS.

## 它是怎么工作的

罗技鼠标底部的 Easy-Switch 按钮，本质上是一条 HID++ 2.0 的 `ChangeHost`（feature `0x1814`）命令。easyflow 做两件事：

1. 轮询光标位置，判断是否贴住了某条屏幕边缘；
2. 贴住一小会儿后，直接给设备发这条命令，让它切到你指定的通道。

所以它和罗技 Flow 不一样：**不走网络、不转发输入**，鼠标始终通过自己的蓝牙/接收器连着当前那台电脑，两台电脑之间不需要通信。

## 支持的设备

支持 HID++ 2.0 `ChangeHost` 的罗技多通道设备，通过蓝牙或 Logi Bolt / Unifying 接收器连接均可。

| 状态 | 设备 |
|---|---|
| 已实测 | MX Anywhere 3S（蓝牙，Windows） |
| 理论可用，未实测 | MX Master 系列、MX Keys 系列、其他支持 Easy-Switch 的设备 |

运行 `easyflow list` 能列出你的设备就说明可用。

## 安装

到 [Releases](../../releases) 下载对应平台的压缩包，解压即用：

- Windows：`easyflow-x86_64-pc-windows-msvc.zip`
- macOS（Apple 芯片）：`easyflow-aarch64-apple-darwin.tar.gz`
- macOS（Intel）：`easyflow-x86_64-apple-darwin.tar.gz`

也可以自己编译（需要 [Rust](https://rustup.rs)）：

```sh
cargo build --release
```

macOS 首次运行如果提示“无法验证开发者”，在终端执行：

```sh
xattr -d com.apple.quarantine ./easyflow
```

macOS 还可能需要在 **系统设置 → 隐私与安全性 → 输入监控** 里允许它访问。

## 快速开始

**1. 先把鼠标分别配对到每台电脑的不同通道**，例如 Windows 用通道 1，Mac 用通道 2。

**2. 在每台电脑上各设置一次**（设置时鼠标要连在这台电脑上）。

- **Windows：直接双击 `easyflow.exe`，不需要终端。** 会弹出向导窗口，自动识别鼠标并读出“这台电脑是通道几”，你只需要点“其他通道的电脑在屏幕的哪一边”。设置完成后 easyflow 常驻屏幕右下角的托盘，右键图标可以暂停、重新配置、设置开机自启或退出。
- **macOS：** 目前用命令行向导：

  ```sh
  easyflow setup
  ```

  回答“其他通道的电脑在这台电脑屏幕的哪一侧”，它会生成配置，并可以设置开机自启、立即在后台启动。

**3.** 把光标推到对应的屏幕边缘，停留约 0.25 秒，鼠标就会切过去。

## 手动配置

`easyflow.toml` 放在程序旁边（也可以放 `~/.config/easyflow.toml`，或用 `-c` 指定）。每台电脑各一份，内容是“这台电脑的某一侧外面是哪个通道”：

```toml
# Windows 在左，macOS 在右（Windows 通道 1，macOS 通道 2）
# Windows 这台写：
[edges]
right = 2

# macOS 这台写：
# [edges]
# left = 1
```

多一台电脑，就多写一行。完整的可选项见 [`easyflow.example.toml`](easyflow.example.toml)：

| 配置项 | 默认 | 说明 |
|---|---|---|
| `[edges]` `left/right/top/bottom` | 无 | 该边缘对应的目标通道（1~9） |
| `dwell_ms` | 250 | 贴边多久才触发，防误触 |
| `cooldown_ms` | 1000 | 两次触发的最短间隔 |
| `edge_margin` | 2 | 距边缘多少像素内算贴边 |
| `only` | 空（全部） | 只切换名字包含这些字符串的设备，如 `["Anywhere"]` |

## 命令

```text
easyflow                    Windows：双击即可（向导 + 托盘图标）
easyflow setup              命令行向导（macOS 首次使用）
easyflow list               列出支持 Easy-Switch 的设备和当前通道
easyflow switch <通道>       立即把设备切到指定通道
easyflow watch [--hidden]   监听光标，贴边切换
easyflow install            开机自启
easyflow uninstall          取消开机自启
```

加 `-v` 可以看到详细的 HID++ 收发数据，用于排查问题。

## 注意事项

- **每台电脑都要运行 easyflow。** 切换命令只能由设备当前连着的那台电脑发出。
- **别切到已睡眠或关机的电脑**，否则设备会停在一个没人接的通道上，只能按设备底部的按钮切回来。
- 触发一次后，光标必须先离开边缘才会再次触发，避免切回来时立刻又被切走。
- 和 Flow 的差别：光标位置不会无缝衔接，剪贴板也不同步。
- 多显示器时，只有整个桌面最外侧的边缘有效。

## 状态

- Windows：已在 MX Anywhere 3S（蓝牙）上验证设备发现、通道读取、贴边检测，以及双击向导和托盘运行。真实的跨电脑切换还需要在两台电脑上完整跑一遍。
- Windows 没有数字签名，首次运行时 SmartScreen 可能提示“未知发布者”，点“更多信息 → 仍要运行”即可。
- 在终端里运行 `easyflow list` 等命令时，Windows 上输出可能出现在下一个提示符之后（程序是图形子系统），属于正常现象。
- macOS：代码已写好并通过 CI 编译，**但还没在真机上完整测试**，欢迎反馈。

## 声明

这是一个独立的个人项目，与罗技（Logitech）没有任何关联，也未获其认可。Logitech、Logi、MX 等是其各自所有者的商标。HID++ 协议的相关知识来自社区公开资料，例如 [Solaar](https://github.com/pwr-Solaar/Solaar) 项目。使用风险自负。

## 许可证

[MIT](LICENSE)
