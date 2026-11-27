# RemoteAppClient

在 Linux 上连接 Windows 远程桌面，或以独立窗口运行服务器发布的 RemoteApp。Rust CLI 负责连接参数、微软 `.rdp` 文件导入和后端进程管理。系统安装的 FreeRDP X11 客户端负责 RDP、NLA/TLS、RAIL 及图形窗口。支持 X11 和启用 XWayland 的 Wayland 会话。

## 安装

| Linux 环境 | 后端包 | 可执行文件 |
| --- | --- | --- |
| Debian 10 / 11 / 12 | `freerdp2-x11` | `xfreerdp` |
| Debian 13 | `freerdp3-x11` | `xfreerdp3` |
| 其他发行版 | FreeRDP 2.x 或 3.x 的 X11 客户端 | `xfreerdp` 或 `xfreerdp3` |

在对应发行版的软件源中安装后端。比如在 Debian 10–12 上使用 `sudo apt install freerdp2-x11`，在 Debian 13 上改用 `sudo apt install freerdp3-x11`。Debian 10 的软件包已归档。

构建需要 Rust 1.63 或更新版本和系统链接器。项目无第三方 Rust 依赖，可离线构建。若要把 GNU/Linux 构建产物部署到 Debian 10，请在 Debian 10 或 glibc 2.28 构建环境中编译。

```sh
cargo build --release --locked --offline
install -Dm755 target/release/remoteapp-client ~/.local/bin/remoteapp-client
~/.local/bin/remoteapp-client doctor
```

以下示例假定 `~/.local/bin` 已加入 `PATH`。客户端优先发现 `xfreerdp3`，再尝试 `xfreerdp`。如需选定后端，可设置 `REMOTEAPP_FREERDP=/absolute/path/to/xfreerdp`。

## 连接

```sh
# 完整 Windows 桌面
remoteapp-client connect pc.example.net --user 'CONTOSO\alice' --size 1280x800

# 独立窗口打开已经发布的 RemoteApp
remoteapp-client connect rds.example.net --user alice --app '||calc'

# 打开从 RD Web 或微软客户端取得的连接文件
remoteapp-client open ./PublishedApp.rdp

# 使用 RD Gateway，要求证书校验通过
remoteapp-client connect pc.example.net --gateway rdgw.example.net --cert strict
```

`connect` 支持主机名、IPv4 和 IPv6，也可用 `host:port` 或 `[IPv6]:port` 指定端口。RemoteApp 名称使用服务器实际配置的发布别名，可用 `--app-args` 传入服务器允许的应用参数。桌面会话支持 `--fullscreen`、`--windowed` 和 `--size`。用 `remoteapp-client --help` 查看完整参数。

`open` 读取 UTF-8 或带 BOM 的 UTF-16 配置，导入地址、账号、域、应用、桌面尺寸、网关和连接代理路由信息。密码、设备重定向、证书策略以及 FreeRDP 专有选项由本机客户端策略决定。剪贴板默认关闭，可用 `--clipboard` 对当前会话开启。密码交互由 FreeRDP 处理。证书默认由 FreeRDP 交互确认，也可用 `--cert strict` 拒绝未验证证书，或用 `--cert tofu` 记录首次信任。

## Windows 兼容范围

- 桌面会话面向启用了远程桌面服务、允许当前账户连接的 Windows 7 SP1 及更新版本，包括支持入站远程桌面的 Windows 客户端和 Windows Server。
- RemoteApp 需要服务器提供 RAIL 并已发布应用，例如 Windows Server 2008 R2 及之后版本的 RD Session Host。应用参数还需符合服务器发布策略。
- RDP 安全层由 FreeRDP 与服务器协商。Windows 7 主机应安装适用的系统更新。连接是否成功取决于两端可共同使用的 TLS/NLA 和认证配置。

[微软远程桌面主机要求](https://learn.microsoft.com/windows-server/remote/remote-desktop-services/remotepc/remote-desktop-allow-access) · [FreeRDP RemoteApp](https://github.com/FreeRDP/FreeRDP/wiki/RemoteApp) · [Debian 10 FreeRDP 手册](https://manpages.debian.org/buster/freerdp2-x11/xfreerdp.1.en.html)

## 验证

```sh
cargo test --locked --offline
```

测试覆盖 FreeRDP 2/3 启动参数、Windows UTF-16 配置导入、RemoteApp 参数保留、临时连接文件权限和清理。
