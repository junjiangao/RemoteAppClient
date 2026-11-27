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

`connect` 支持主机名、IPv4 和 IPv6，也可用 `host:port` 或 `[IPv6]:port` 指定端口。RemoteApp 名称使用服务器实际配置的发布别名，可用 `--app-args` 传入服务器允许的应用参数。通过 RD Connection Broker 连接时，优先使用 RD Web 导出的配置，也可通过 `--load-balance-info` 传入发布集合的路由令牌。桌面会话支持 `--fullscreen`、`--windowed` 和 `--size`。用 `remoteapp-client --help` 查看完整参数。

`open` 读取 UTF-8 或带 BOM 的 UTF-16 配置，导入地址、账号、域、应用、桌面尺寸、网关和连接代理路由信息。密码、设备重定向、证书策略以及 FreeRDP 专有选项由本机客户端策略决定。剪贴板默认关闭，可用 `--clipboard` 对当前会话开启。密码交互由 FreeRDP 处理。证书默认由 FreeRDP 交互确认，也可用 `--cert strict` 拒绝未验证证书，或用 `--cert tofu` 记录首次信任。

## 并行运行 RemoteApp

```sh
remoteapp-client connect rds.example.net --user alice \
  --app '||calc' --app '||notepad' --app-args 'C:\Notes.txt'

remoteapp-client open ./Calculator.rdp './Text Editor.rdp' \
  --performance low-bandwidth --log-dir "$HOME/.local/state/remoteapp-client"
```

批量模式为每个应用启动独立的 Rust 客户端和 FreeRDP 连接。每条连接在自己的终端中交互处理认证和证书，可关闭对应的应用窗口或终端。一个连接退出或启动失败时，客户端继续保留其他连接。批量模式需要 `x-terminal-emulator` 或 `xterm`。也可通过 `REMOTEAPP_TERMINAL` 指定支持 `-T TITLE -e EXECUTABLE ARG...` 的终端程序。

同一账号的并发连接由 RDS 主机和连接代理控制。如果服务器将同一账号限制为一个会话，后启动的连接可能接管先前的会话。该模式按应用创建连接。[微软 RDS 单会话策略](https://learn.microsoft.com/en-us/windows/client-management/mdm/policy-csp-admx-terminalserver#ts_single_session) · [FreeRDP 多应用连接行为](https://github.com/FreeRDP/FreeRDP/issues/12625)

## 显示性能和日志

| `--performance` | 行为 |
| --- | --- |
| `balanced`（默认） | 根据连接协商网络类型，启用 RDP 压缩，关闭壁纸和菜单动画。 |
| `low-bandwidth` | 使用低带宽网络类型，并关闭拖动时的完整窗口更新，减少重绘。 |
| `compatibility` | 使用已安装 FreeRDP 的原始显示设置。用于排查旧主机或驱动兼容性。 |

默认日志级别为 `warn`。用 `--log-level info` 查看每个应用的启动、退出状态和运行时间，用 `debug` 获取 FreeRDP 的详细诊断。指定 `--log-dir DIR` 后，每个连接各写一个权限为 `0600` 的日志，认证和证书交互仍在对应的终端中进行。

## Windows 兼容范围

- 桌面会话面向启用了远程桌面服务、允许当前账户连接的 Windows 7 SP1 及更新版本，包括支持入站远程桌面的 Windows 客户端和 Windows Server。
- RemoteApp 需要服务器提供 RAIL 并已发布应用，例如 Windows Server 2008 R2 及之后版本的 RD Session Host。应用参数还需符合服务器发布策略。
- RDP 安全层由 FreeRDP 与服务器协商。Windows 7 主机应安装适用的系统更新。连接是否成功取决于两端可共同使用的 TLS/NLA 和认证配置。

[微软远程桌面主机要求](https://learn.microsoft.com/windows-server/remote/remote-desktop-services/remotepc/remote-desktop-allow-access) · [FreeRDP RemoteApp](https://github.com/FreeRDP/FreeRDP/wiki/RemoteApp) · [Debian 10 FreeRDP 手册](https://manpages.debian.org/buster/freerdp2-x11/xfreerdp.1.en.html)

## 验证

```sh
cargo test --locked --offline
```

测试覆盖 FreeRDP 2/3 启动参数、Windows UTF-16 配置导入、多应用并发启动、单应用失败时的会话隔离、显示参数以及日志权限。
