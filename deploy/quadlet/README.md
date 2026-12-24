# Quadlet 部署：Pod + MicroWARP

Manga Reader 以 Podman Quadlet 部署，`manga-reader` 与 MicroWARP（内核
WireGuard + microsocks）运行在同一个 pod 里，共享网络命名空间，出站流量经
WARP 进入 Cloudflare。

## 拓扑

```text
pod: manga-reader-pod（共享 netns，发布 127.0.0.1:5173 → 8080）
├── manga-reader-pod-infra   pod 基础容器（持有 netns）
├── manga-reader-warp        MicroWARP（内核 WireGuard + microsocks）
│     ├── wg0                pod netns 默认路由接管（双栈）
│     ├── microsocks -i 127.0.0.1 -p 1080  SOCKS5（仅 pod 回环，无认证）
│     └── /etc/wireguard（命名卷 manga-reader-warp_data，保存 wg0.conf）
└── systemd-manga-reader     应用（Rust + 内嵌前端）
      ├── HTTP_PROXY/HTTPS_PROXY=socks5://127.0.0.1:1080
      ├── 数据卷 manga-reader-public_backend_data → /app/data
      └── HealthCmd: /healthz
```

出站链路：

```text
manga-reader → socks5://127.0.0.1:1080（microsocks）→ wg0 → Cloudflare WARP 出口
```

使用显式代理而不是只依赖 WARP 接管路由，是为了 **fail closed**：MicroWARP
未就绪时 1080 无监听（或健康检查失败被重建），后端请求直接失败，不会静默回退成直连。

## 文件

| 文件 | 作用 |
|---|---|
| `manga-reader.pod` | 创建 pod、发布端口、设置 WireGuard / 双栈需要的 netns sysctl |
| `manga-reader-warp.container` | MicroWARP（`ghcr.io/ccbkkb/microwarp`），内核 WireGuard + microsocks |
| `manga-reader.container` | 应用容器，加入 pod，指向 pod 内 SOCKS5 代理 |

## 安装 / 升级

```bash
sudo cp deploy/quadlet/manga-reader.pod \
        deploy/quadlet/manga-reader.container \
        deploy/quadlet/manga-reader-warp.container \
        /etc/containers/systemd/

sudo systemctl daemon-reload
sudo systemctl restart manga-reader.service
```

- Quadlet 单元无法 `systemctl enable`，`manga-reader.container` 里的
  `[Install] WantedBy=multi-user.target` 由 generator 在开机时应用
  （生成 `/run/systemd/generator/multi-user.target.wants/manga-reader.service`）。
- `manga-reader.service` 会通过 `Wants=` 拉起 `manga-reader-warp.service`；
  两个容器都通过 `Pod=` 绑定到 pod。
- 端口发布必须写在 `.pod` 的 `PublishPort`，容器单元不能再写 `PublishPort`。
- 从 `caomingjun/warp` 迁移：沿用原命名卷 `manga-reader-warp_data`，但挂载点
  改为 `/etc/wireguard`。旧的 `warp-cli` 注册数据会被忽略，MicroWARP 首次启动
  会下载 `wgcf` 并重新注册一次；旧数据保留在卷内，便于回滚。

## 宿主前置条件

1. **rootful Podman**，且宿主机内核支持 WireGuard（`wireguard` 模块可加载或已
   内置）。MicroWARP 容器通过 `NET_ADMIN` + `SYS_MODULE` 创建 `wg0` 并改写
   路由，不再需要 `/dev/net/tun`。可在宿主机预先加载：

   ```bash
   sudo modprobe wireguard
   lsmod | grep wireguard
   ```

   若内核没有 WireGuard 模块，可在单元里改用 `TUNNEL_PROTOCOL=masque`
   （usque 用户态 MASQUE，内存占用明显更高）。
2. `ufw` 若处于默认 `deny (routed)`，必须放行 pod 网桥的转发，否则 pod 完全没有
   出网，MicroWARP 连注册 API / 下载 wgcf 都会超时：

   ```bash
   ufw route allow in on podman0
   ```

   该命令会写入 `/etc/ufw/user.rules`，重启后仍生效。
3. 首次启动需要从 GitHub 下载 `wgcf`；若宿主机访问 GitHub 受限，在
   `manga-reader-warp.container` 中设置 `GH_PROXY`。
4. `.env` 里的 `HTTP_PROXY` / `HTTPS_PROXY` 会被单元里的 `Environment=` 覆盖为
   `socks5://127.0.0.1:1080`；内网地址（MinIO / 数据库 / 服务名）继续放在
   `.env` 的 `NO_PROXY` 中。

## 验证

```bash
# 隧道与代理进程
sudo podman exec manga-reader-warp ip -brief link show wg0
sudo podman top manga-reader-warp pid user comm args

# 代理是否真的走 Cloudflare（期望 warp=on / warp=plus）
sudo podman exec manga-reader-warp curl -4 -fsS --socks5 127.0.0.1:1080 \
  https://1.1.1.1/cdn-cgi/trace | grep -E '^(warp|ip)='

# 代理容器健康状态
sudo podman inspect manga-reader-warp --format '{{.State.Health.Status}}'

# 应用健康
curl -fsS http://127.0.0.1:5173/healthz

# 容器状态
sudo podman ps --filter name=manga-reader
```

## 故障排查

| 现象 | 原因 / 处理 |
|---|---|
| `curl: (7) Failed to connect to 127.0.0.1 port 1080` | MicroWARP 尚未就绪（首次注册/下载 wgcf，或 `wg-quick up wg0` 失败后重启中）。先看 `podman logs manga-reader-warp`。 |
| pod 内 `curl http://1.1.1.1` 超时、DNS 超时 | 宿主转发被拦。检查 `ufw status verbose`，执行 `ufw route allow in on podman0`。 |
| 日志出现 `wg-quick up wg0 失败` / `operation not permitted` | 宿主机缺少 WireGuard 内核模块，或容器缺少 `NET_ADMIN` / `SYS_MODULE`。宿主机执行 `modprobe wireguard`，或改用 `TUNNEL_PROTOCOL=masque`；检查 `manga-reader-warp.container` 的 `AddCapability`。 |
| 日志出现 `wgcf 二进制下载失败` / 注册失败 | 出口不通或 GitHub 不可达。先修好宿主机转发；仍失败时设置 `GH_PROXY`，或稍后重试（避免反复删卷触发 Cloudflare 注册限流）。 |
| 健康检查不健康、容器反复重启 | 隧道握手失败或出口被封。用 `podman exec manga-reader-warp ip -brief link show wg0`、`wg show wg0` 与 trace 命令确认；可尝试 `ENDPOINT_IP` 换节点或 `TUNNEL_PROTOCOL=masque`。 |
| 注册配置损坏（`wg0.conf`） | 停容器后删除卷 `manga-reader-warp_data`，再启动会重新注册（会触发一次新注册）。 |
| ExHentai 返回 sad panda | 与 WARP 无必然关系。先用同一份 Cookie 从宿主机直连对比；若直连也 sad panda，说明 `igneous` / `ipb_member_id` / `ipb_pass_hash` 需要从浏览器重新复制。 |

## 变更记录

### 迁移到 MicroWARP（2026-12-24）

- `manga-reader-warp.container`：镜像从 `docker.io/caomingjun/warp:latest` 换成
  `ghcr.io/ccbkkb/microwarp:latest`（内核 WireGuard 默认 + 可选 MASQUE，
  microsocks SOCKS5）；监听收窄到 pod 内 `127.0.0.1:1080` 并显式
  `ALLOW_NO_AUTH=1`；能力改为 `NET_ADMIN` + `SYS_MODULE`，移除
  `/dev/net/tun`、`MKNOD`、`AUDIT_WRITE`；注册数据挂载点改为
  `/etc/wireguard`；健康检查改为经 SOCKS 探测 Cloudflare trace。
- `manga-reader.pod`：补齐 MicroWARP 需要的 netns sysctl
  （`src_valid_mark`、IPv6 启用/默认启用、IPv6 forwarding）。
- `manga-reader.container`：代理地址保持 `socks5://127.0.0.1:1080` 不变，仅更新注释。

### `dcb35398` feat(deploy): run manga-reader in a pod behind Cloudflare WARP

- 新增 `manga-reader.pod`：端口发布从容器移到 pod，设置
  `net.ipv6.conf.all.disable_ipv6=0`、`net.ipv4.conf.all.src_valid_mark=1`
- 新增 `manga-reader-warp.container`：WARP 客户端，挂载 tun 设备，
  授予 `NET_ADMIN` / `MKNOD` / `AUDIT_WRITE`，注册信息持久化到命名卷
- `manga-reader.container`：加入 pod、移除 `PublishPort`、
  `HTTP_PROXY/HTTPS_PROXY` 指向 pod 内 gost、`Wants/After` WARP 服务

### `3c4926d` fix(deploy): enable boot start and document pod egress firewall rule

- 为应用单元增加 `[Install] WantedBy=multi-user.target`，保证开机自启
- 在 `manga-reader.pod` 中记录宿主 `ufw route allow in on podman0` 前置条件

### 服务器侧操作（2026-11-12，tokyo-server）

1. `ufw route allow in on podman0`：修复 ufw 默认 `deny routed` 导致的容器无出网。
2. `systemctl restart manga-reader-warp.service`：在有出网的情况下重新注册并连接 WARP。
3. 冷启动验证：`manga-reader.service`、`manga-reader-warp.service`、
   `manga-reader-pod.service` 均 active，WARP `Connected`，trace 为 `warp=on`。
4. ExHentai 仍 sad panda；宿主机直连同样如此，先按 Cookie 失效处理（在应用内重新保存该账号的
   Cookie），暂不归因于 WARP 出口。
