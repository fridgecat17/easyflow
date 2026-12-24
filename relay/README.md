# easyflow-relay

剪切板中转，只监听服务器本机 `127.0.0.1:47657`，客户端经 SSH 转发访问。

服务器：放好 `easyflow-relay.py` 和 `token`，再用附带的 systemd 单元启动。

在用户目录的 `easyflow.toml` 填写 `clip_relay_ssh`、`clip_relay_token`（勿提交）。Windows：`%LOCALAPPDATA%\easyflow\easyflow.toml`；macOS：`~/.config/easyflow.toml`。局域网能直连时不走中转。
