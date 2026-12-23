# easyflow-relay

独立剪切板中转，**只监听 `127.0.0.1:47657`**。外网不能直连，客户端经 SSH 本地转发访问。

不放入 k3s：避免占用集群入口、误暴露 NodePort，也方便单独重启。

## 服务器

```bash
mkdir -p ~/easyflow-relay
# 放入 easyflow-relay.py 与 token（一行随机字符串，权限 600）
sudo cp easyflow-relay.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now easyflow-relay
```

## 本机

`easyflow.toml`（勿提交）：

```toml
clipboard_sync = true
clip_relay_ssh = "my-vps"       # 你自己的 ~/.ssh/config Host，不要写公网 IP 到仓库
clip_relay_token = "与服务器 token 相同"
# clip_relay_port = 47657
```

两边都要能用该 Host 密钥登录。局域网直连成功时不走中转。真实地址和 token 只放本机配置。
