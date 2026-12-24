# Manga Reader 部署文档

> 部署主机：`tokyo-server`（Debian GNU/Linux 13 trixie）
> 运行时：Podman 5.4.2 + Quadlet（systemd 生成单元）
> 对外入口：Cloudflare Tunnel（cloudflared）
> 出站出口：MicroWARP（pod 内容器共享 netns，内核 WireGuard + microsocks）

---

## 1. 架构概览

```
Internet
   │  HTTPS
   ▼
Cloudflare Edge
   │  Tunnel（token 模式，无需开放 80/443）
   ▼
cloudflared.service ──► http://127.0.0.1:5173
                              │  (pod 发布端口)
                              ▼
                ┌──────────────────────────────┐
                │ pod: manga-reader-pod        │
                │  netns 共享                   │
                │                              │
                │  manga-reader  ──┐           │
                │   :8080          │ socks5    │
                │                  ▼           │
                │            127.0.0.1:1080    │
                │      （MicroWARP / microsocks）│
                │                  │           │
                │        wg0（内核 WireGuard）  │
                └──────────────────┼───────────┘
                                   ▼
                          Cloudflare WARP 出口
                                   │
                                   ▼
                     外站 / R2 / 上游 API
```

设计要点：

- **单一镜像**：Rust API 与前端静态资源同镜像，容器监听 `:8080`。
- **fail-closed 出站**：后端所有出站请求强制走 pod 内 `127.0.0.1:1080`（SOCKS5）。
  WARP 未就绪时请求直接失败，**不会静默回退直连**。
- **启动即校验**：应用启动时检查 R2 存储桶，失败则 `exit 1`，由 systemd 重启。
  因此 **WARP 不可用会导致后端崩溃重启 → 入口 502**。
- **端口只绑回环**：`127.0.0.1:5173`，公网访问统一经 Cloudflare Tunnel。

---

## 2. 主机前置条件

| 项目 | 要求 / 现状 |
| --- | --- |
| OS | Debian 13 (trixie)，x86_64 |
| Podman | 5.4.2（需支持 Quadlet 与 `HealthOnFailure=`） |
| 内核 | 支持 WireGuard（`wireguard` 模块可加载或已内置） |
| 防火墙 | ufw 启用，需放行 podman0 转发 |
| 时间同步 | 已启用（日志与证书依赖） |

安装/检查依赖：

```bash
apt-get update
apt-get install -y podman
sudo modprobe wireguard     # 宿主机需能加载 WireGuard 模块（或内核已内置）
lsmod | grep wireguard
podman --version
```

> MicroWARP 默认走内核 WireGuard，容器通过 `NET_ADMIN` + `SYS_MODULE` 创建
> `wg0` 并改写路由，不再需要 `/dev/net/tun`。若宿主机内核没有 WireGuard 模块，
> 可在 `manga-reader-warp.container` 设置 `TUNNEL_PROTOCOL=masque` 改用 usque
> 用户态 MASQUE（内存占用更高）。

ufw 关键规则（WARP 需要容器流量经 podman0 转发，否则连 WARP API 都会超时）：

```bash
ufw route allow in on podman0
ufw status numbered          # 应能看到 "Anywhere FWD Anywhere on podman0"
```

> 该规则已持久化到 `/etc/ufw`，重启后仍生效。

---

## 3. 文件清单

| 路径 | 作用 |
| --- | --- |
| `/etc/containers/systemd/manga-reader.pod` | 创建 pod、发布端口、netns sysctl |
| `/etc/containers/systemd/manga-reader.container` | 后端应用容器 |
| `/etc/containers/systemd/manga-reader-warp.container` | MicroWARP（内核 WireGuard + microsocks） |
| `/root/manga-reader-public/.env` | 应用配置（含密钥，权限应 600） |
| `/etc/cloudflared/token` | Tunnel token（权限应 600） |
| `/etc/systemd/system/cloudflared.service` | Tunnel 客户端服务 |
| 卷 `manga-reader-public_backend_data` | SQLite 数据 `/app/data` |
| 卷 `manga-reader-warp_data` | MicroWARP 注册信息 `/etc/wireguard/wg0.conf` |

> ⚠️ 不要删除 `manga-reader-warp_data`：WARP 有注册频率限制，删卷会触发重新注册。
> 迁移到 MicroWARP 后，`/etc/wireguard/wg0.conf` 写入同一个卷；旧的
> `/var/lib/cloudflare-warp` 数据保留在卷内但不再使用，便于回滚。
> 清理时避免 `podman system prune --volumes` 误删在用卷。

---

## 4. 部署步骤

### 4.1 准备配置目录与 `.env`

```bash
install -d -m 700 /root/manga-reader-public
install -m 600 /dev/null /root/manga-reader-public/.env
```

`.env` 必须是 `KEY=VALUE` 纯文本（经 `podman --env-file` 注入，**不做 `$` 展开**）。
当前使用的键：

| 键 | 说明 |
| --- | --- |
| `ALL_PROXY` | 出站代理，`socks5://127.0.0.1:1080` |
| `JWT_SECRET` | JWT 签名密钥（随机长字符串） |
| `MANGA_READER_DB_DRIVER` | 数据库驱动（SQLite） |
| `MANGA_READER_AUTH_COOKIE_SECURE` | 认证 Cookie 是否仅 HTTPS |
| `MANGA_READER_METRICS_ENABLED` | 是否开启 metrics |
| `MANGA_READER_METRICS_TOKEN` | metrics 访问令牌 |
| `MANGA_READER_SYNC_ENABLED` | 是否启用同步任务 |
| `MANGA_READER_SYNC_REQUEST_TIMEOUT` | 同步请求超时 |
| `MANGA_READER_WEBAUTHN_RP_ID` | WebAuthn RP ID（域名） |
| `MANGA_READER_WEBAUTHN_RP_NAME` | WebAuthn 显示名 |
| `MANGA_READER_WEBAUTHN_RP_ORIGINS` | 允许的源（逗号分隔） |
| `ZIP_ENABLED` | 是否启用打包下载 |
| `ZIP_PROVIDER` | 对象存储类型（如 `r2`） |
| `ZIP_ENDPOINT` | S3/R2 端点 |
| `ZIP_BUCKET` | 存储桶名 |
| `ZIP_REGION` | 区域 |
| `ZIP_ACCESS_KEY` / `ZIP_SECRET_KEY` | 存储凭据 |
| `ZIP_USE_SSL` | 是否使用 HTTPS |
| `ZIP_PREFIX` | 对象前缀 |
| `ZIP_PART_SIZE` | 分片大小 |
| `ZIP_CONCURRENCY` | 并发数 |
| `ZIP_PRESIGN_DOWNLOAD` / `ZIP_PRESIGN_EXPIRY` | 预签名下载开关与有效期 |

说明：

- 代理地址在 `.container` 中已显式覆盖为 `socks5://127.0.0.1:1080`，`.env` 里的宿主代理地址不会生效。
- 当前 `.env` **未设置 `NO_PROXY`**，因此 R2 等所有出站都经 WARP。
  若某些内网地址需要直连，请追加 `NO_PROXY=host1,host2,10.0.0.0/8`。
- 首次启动 MicroWARP 需要从 GitHub 下载 `wgcf` 并注册设备；GitHub 访问不通时在
  `manga-reader-warp.container` 设置 `GH_PROXY`。

### 4.2 放置 Quadlet 文件

三个文件必须一起放到 `/etc/containers/systemd/`。

`manga-reader.pod`：

```ini
[Unit]
Description=Manga Reader pod (manga-reader + MicroWARP)

[Pod]
PodName=manga-reader-pod
PublishPort=127.0.0.1:5173:8080
PodmanArgs=--sysctl=net.ipv4.conf.all.src_valid_mark=1 --sysctl=net.ipv6.conf.all.disable_ipv6=0 --sysctl=net.ipv6.conf.default.disable_ipv6=0 --sysctl=net.ipv6.conf.all.forwarding=1

[Service]
Restart=always
RestartSec=5
```

`manga-reader.container`：

```ini
[Unit]
Wants=manga-reader-warp.service
After=manga-reader-warp.service

[Container]
Image=ghcr.io/yusgsysh/manga-reader-rs:latest
Pod=manga-reader.pod
EnvironmentFile=/root/manga-reader-public/.env
Environment=HTTP_PROXY=socks5://127.0.0.1:1080
Environment=HTTPS_PROXY=socks5://127.0.0.1:1080
Environment=EHENTAI_PORT=:8080
Environment=MANGA_READER_DB_PATH=/app/data/manga-reader.db
Volume=manga-reader-public_backend_data:/app/data
NoNewPrivileges=true
DropCapability=all
PidsLimit=512
HealthCmd=wget -qO- http://127.0.0.1:8080/healthz || exit 1
HealthInterval=30s
HealthRetries=3
HealthStartPeriod=10s
PodmanArgs=--log-opt max-size=10m --log-opt max-file=3

[Service]
Restart=always
RestartSec=5

[Install]
WantedBy=multi-user.target
```

`manga-reader-warp.container`：

```ini
[Container]
Image=ghcr.io/ccbkkb/microwarp:latest
ContainerName=manga-reader-warp
Pod=manga-reader.pod
# 仅监听 pod netns 回环，1080 不发布到宿主机；无认证仅限 pod 内可达。
Environment=BIND_ADDR=127.0.0.1
Environment=BIND_PORT=1080
Environment=ALLOW_NO_AUTH=1
# wireguard（内核 wg0，默认）| masque（usque 用户态，WireGuard 被封时备用）
Environment=TUNNEL_PROTOCOL=wireguard
Environment=ENABLE_IPV6=1
# 可选：自定义 WireGuard 节点 / 首次下载 wgcf 的 GitHub 代理前缀
#Environment=ENDPOINT_IP=162.159.192.1:4500
#Environment=GH_PROXY=
Volume=manga-reader-warp_data:/etc/wireguard
AddCapability=NET_ADMIN
AddCapability=SYS_MODULE
PidsLimit=256

# 经 SOCKS 访问 Cloudflare trace，确认隧道真的可用；失败 -> kill 容器 ->
# Restart=always 拉起，避免隧道掉线但 microsocks 仍在监听。
HealthCmd=curl -4 -fsS --max-time 10 --socks5 127.0.0.1:1080 https://1.1.1.1/cdn-cgi/trace | grep -q -e warp=on -e warp=plus
HealthInterval=30s
HealthRetries=3
HealthStartPeriod=60s
HealthOnFailure=kill

PodmanArgs=--log-opt max-size=10m --log-opt max-file=3

[Service]
Restart=always
RestartSec=5
```

> MicroWARP 容器**不要**加 `NoNewPrivileges=true` / `DropCapability=all`，否则无法创建 `wg0`、改写路由。
> WireGuard 路径不支持 WARP+ 授权码；如需 WARP+ 或 WireGuard UDP 被封锁，可改用
> `TUNNEL_PROTOCOL=masque`（usque 用户态，内存占用更高，可用 `GOMEMLIMIT` 限制）。

### 4.3 生成并启动

```bash
systemctl daemon-reload
systemctl start manga-reader.service   # 会连带拉起 pod 与 manga-reader-warp
systemctl status manga-reader-pod manga-reader-warp manga-reader --no-pager
```

Quadlet 单元无法 `systemctl enable`，由 `[Install] WantedBy=multi-user.target` 在开机时自动生成并启动。

---

## 5. Cloudflare Tunnel

`cloudflared.service` 以 token 模式运行，不监听公网端口：

```bash
systemctl cat cloudflared
# ExecStart=/usr/bin/cloudflared --no-autoupdate tunnel run --token-file /etc/cloudflared/token
```

公网主机名 → 源站的映射在 **Cloudflare Zero Trust 控制台**配置，Public Hostname 的 Service 指向：

```
http://127.0.0.1:5173
```

修改 ingress 后无需重启本机服务；token 轮换则更新 `/etc/cloudflared/token` 后 `systemctl restart cloudflared`。

---

## 6. 健康检查与自愈

| 层 | 机制 | 行为 |
| --- | --- | --- |
| 应用 | `HealthCmd` 探测 `/healthz`（30s/3 次） | 仅标记 unhealthy；进程退出由 `Restart=always` 拉起 |
| WARP | 经 SOCKS 探测 Cloudflare trace 含 `warp=on` / `warp=plus`（30s/3 次） | `HealthOnFailure=kill` → 容器被 kill → systemd 自动重建 |
| 启动顺序 | `Wants/After=manga-reader-warp.service` | WARP 先起，后端随后 |
| 出口 | fail-closed | WARP 不可用时出站直接失败，不回落直连 |

WARP 健康检查是必要的：MicroWARP entrypoint 最终 `exec microsocks`，隧道握手
失败或掉线时 microsocks 仍可能是 running；健康检查失败会触发 kill 重建。

---

## 7. 部署后验证清单

```bash
# 1) 服务与 pod
systemctl is-active manga-reader manga-reader-warp manga-reader-pod
podman pod ps

# 2) MicroWARP 状态与出口
podman exec manga-reader-warp ip -brief link show wg0
podman exec manga-reader-warp curl -4 -fsS --max-time 20 \
  --socks5 127.0.0.1:1080 https://1.1.1.1/cdn-cgi/trace \
  | grep -E '^(ip|warp|loc)='
# 期望：wg0 UP / warp=on（或 warp=plus）

# 3) 容器健康
podman inspect manga-reader-warp --format '{{.State.Health.Status}}'
podman inspect manga-reader      --format '{{.State.Health.Status}}'

# 4) 后端探活
curl -i --max-time 10 http://127.0.0.1:5173/healthz
# 期望：HTTP/1.1 200 OK

# 5) 入口链路
journalctl -u cloudflared -n 50 --no-pager | grep -i error
# 不应持续出现 "Unable to reach the origin service"
```

---

## 8. 日常运维

### 更新镜像

```bash
podman pull ghcr.io/yusgsysh/manga-reader-rs:latest
systemctl restart manga-reader.service
```

> Quadlet 启动时会检查/拉取镜像；`restart` 即可滚动到最新镜像。

### 查看日志

```bash
journalctl -u manga-reader -f          # 应用
journalctl -u manga-reader-warp -f     # MicroWARP / microsocks
journalctl -u cloudflared -f           # 隧道
podman logs --tail 100 manga-reader-warp
```

日志轮转：容器日志 `max-size=10m`、`max-file=3`。

### 重启顺序

```bash
systemctl restart manga-reader-warp     # 先恢复出口
systemctl restart manga-reader          # 再启后端（会重新做存储桶校验）
```

单独重启后端不会重建 pod；需要重建网络时再 `systemctl restart manga-reader-pod`。

### 备份

```bash
# 应用数据（SQLite）
podman volume export manga-reader-public_backend_data -o /root/backup/mr-data-$(date +%F).tar

# 配置与单元
tar czf /root/backup/mr-conf-$(date +%F).tgz \
  /etc/containers/systemd/manga-reader.* \
  /root/manga-reader-public/.env
```

---

## 9. 故障排查

### 9.1 页面 502

按链路自下而上排查：

```bash
curl -i http://127.0.0.1:5173/healthz        # 后端是否活着
systemctl status manga-reader --no-pager     # 是否在重启循环
journalctl -u cloudflared -n 100 --no-pager  # 是否 origin unreachable
```

**典型根因（已实际发生）**：

```
MicroWARP 隧道掉线 / wg0 不可用 / 注册数据卷丢失
  → microsocks:1080 无可用出口，出站失败
  → 启动时 R2 桶校验失败 "storage bucket check failed"
  → 应用 exit 1，systemd 每 5 秒重启（NRestarts 持续增长）
  → cloudflared 拿不到源站 → 用户侧 502
```

判定命令：

```bash
podman inspect manga-reader-warp --format '{{.State.Health.Status}}'
podman top manga-reader-warp pid user comm args      # 应有 microsocks
podman exec manga-reader-warp ip -brief link show wg0
podman exec manga-reader-warp wg show wg0
```

恢复：

```bash
systemctl restart manga-reader-warp
podman exec manga-reader-warp curl -4 -fsS --socks5 127.0.0.1:1080 \
  https://1.1.1.1/cdn-cgi/trace | grep -E '^(warp|ip)='
systemctl restart manga-reader
```

若 `wg0.conf` 损坏或注册数据丢失（`MicroWARP` 日志提示注册失败/无配置）：

```bash
podman stop manga-reader-warp
podman volume rm manga-reader-warp_data
systemctl restart manga-reader-warp     # 下载 wgcf 自动重新注册并连接
```

### 9.2 MicroWARP 连不上（容器 running 但无出口）

```bash
podman logs --tail 100 manga-reader-warp
podman exec manga-reader-warp ip -brief link show wg0
podman exec manga-reader-warp wg show wg0
ufw status | grep podman0        # 必须有 FWD allow
ip link show | grep -i wireguard
```

常见原因：

- ufw 未放行 `podman0` 转发；
- 宿主机缺少 WireGuard 内核模块，或容器缺少 `NET_ADMIN` / `SYS_MODULE`
  → 宿主机 `modprobe wireguard`，或改用 `TUNNEL_PROTOCOL=masque`；
- 宿主机 IPv6 异常导致 `wg-quick up wg0` 失败 → 设 `ENABLE_IPV6=0` 或改用 MASQUE；
- 首次注册下载 `wgcf` 失败（GitHub 不可达）→ 设置 `GH_PROXY`；
- 注册数据卷被删 / 损坏 → 重新注册（注意 Cloudflare 注册限流）；
- 出口 IP 被目标站点封禁（WARP 共享 IP，部分站点会 403/429）。

### 9.3 后端启动即退出

```bash
journalctl -u manga-reader -o cat -n 50 | grep -E "storage|failed|ERROR"
```

若为 `storage bucket check failed`，先确认：

1. WARP 出口正常（见 9.2）；
2. `ZIP_ENDPOINT / ZIP_BUCKET / ZIP_ACCESS_KEY / ZIP_SECRET_KEY` 正确；
3. 存储桶存在且凭据有读写权限；
4. 如目标需要直连，检查是否需要配置 `NO_PROXY`。

### 9.4 端口被占用 / pod 起不来

```bash
ss -ltnp | grep 5173
podman pod ps -a
journalctl -u manga-reader-pod -n 100 --no-pager
```

`PublishPort` 只能写在 `.pod` 中，容器单元里再写会与 pod 冲突。

---

## 10. 回滚

迁移到 MicroWARP 前的备份与回滚（旧镜像的 `warp-cli` 注册数据仍保留在
`manga-reader-warp_data` 卷的 `/var/lib/cloudflare-warp`，无需重新注册）：

```bash
cp -a /etc/containers/systemd/manga-reader-warp.container.bak.<时间戳> \
      /etc/containers/systemd/manga-reader-warp.container
systemctl daemon-reload
systemctl restart manga-reader-warp
```

迁移时建议先备份三个 Quadlet 单元：

```bash
tar czf /root/backup/mr-quadlet-$(date +%F).tgz \
  /etc/containers/systemd/manga-reader.pod \
  /etc/containers/systemd/manga-reader.container \
  /etc/containers/systemd/manga-reader-warp.container
```

镜像回滚：

```bash
podman images | grep manga-reader
# 将 Image= 固定为具体 tag/digest 后
systemctl daemon-reload && systemctl restart manga-reader
```

---

## 11. 已知注意事项

1. **文件拼写**：单元文件名是 `manga-reader.*`，不是 `mange-reader.*`。
2. **fail-closed 是刻意设计**：WARP 掉线时宁可 502，也不泄露真实出口 IP。
3. **WARP 是共享出口**：Cloudflare WARP 的出口 IP 可能被部分站点风控，遇到 403/429 属预期。
4. **单点**：pod 内 WARP 是唯一出口；如需高可用，应增加备用代理并调整 `HTTP_PROXY` 策略。
5. **磁盘**：主机 23G，镜像与日志会累积，建议定期 `podman image prune`（**不要**加 `--volumes`）。
6. **MicroWARP 首次启动**：需联网下载 `wgcf` 并重新注册，旧卷中的 `warp-cli` 注册不会被使用；
   若 GitHub 不可达，设置 `GH_PROXY`。
