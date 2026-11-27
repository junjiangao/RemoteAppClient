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

## 在同一会话中运行多个 RemoteApp

```sh
remoteapp-client connect rds.example.net --user alice \
  --app '||calc' --app '||notepad' --app-args 'C:\Notes.txt'

remoteapp-client open ./Calculator.rdp './Text Editor.rdp' \
  --performance low-bandwidth --log-dir "$HOME/.local/state/remoteapp-client"
```

一次命令只建立一条 RDP 连接。认证完成后，客户端在同一个 RAIL 通道上依次请求启动各应用。每个应用在独立窗口里运行，关闭某个窗口不会主动断开连接，服务器拒绝某个应用后仍会尝试启动其余应用。多个 `.rdp` 文件的服务器、账号、网关和连接代理路由必须一致。每次命令建立自己的会话，连接断开时会影响该会话内所有窗口。

### 构建共享会话后端

单应用和桌面连接可继续使用发行版的 FreeRDP。批量模式需要带仓库中 RAIL 启动队列扩展的 FreeRDP X11 后端。下例使用 FreeRDP 2.11.7，适用于 Debian 10，也可使用已验证的 FreeRDP 3.15.0 源码。先下载并解压 [FreeRDP 源码](https://github.com/FreeRDP/FreeRDP/releases)。

```sh
sudo apt install build-essential cmake pkg-config python3 libssl-dev zlib1g-dev \
  libx11-dev libxext-dev libxinerama-dev libxcursor-dev libxrandr-dev libxrender-dev \
  libxi-dev libxkbfile-dev libxtst-dev libxv-dev libxfixes-dev

# 在 RemoteAppClient 仓库根目录运行，源目录按实际路径修改
source_dir=/path/to/FreeRDP-2.11.7
python3 freerdp/prepare.py "$source_dir"
prefix="$HOME/.local/lib/remoteapp-freerdp"
cmake -S "$source_dir" -B "$source_dir/build-remoteapp" \
  -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX="$prefix" \
  -DCMAKE_INSTALL_LIBDIR=lib -DCMAKE_INSTALL_RPATH="$prefix/lib" \
  -DWITH_X11=ON -DWITH_SERVER=OFF -DWITH_MANPAGES=OFF \
  -DWITH_CLIENT_SDL=OFF -DWITH_FFMPEG=OFF -DWITH_SWSCALE=OFF \
  -DWITH_CUPS=OFF -DWITH_FUSE=OFF -DWITH_UNICODE_BUILTIN=ON -DCHANNEL_URBDRC=OFF
cmake --build "$source_dir/build-remoteapp" --target install -- -j2

mkdir -p "$HOME/.local/bin"
# FreeRDP 3 的构建产物可能名为 xfreerdp3
backend="$prefix/bin/xfreerdp3"
[ -x "$backend" ] || backend="$prefix/bin/xfreerdp"
ln -s "$backend" "$HOME/.local/bin/xfreerdp-remoteapp"
remoteapp-client doctor
```

也可用 `REMOTEAPP_FREERDP` 指定编译后的可执行文件。批量模式在启动连接前检查后端能力。应用启动由微软 [RAIL Client Execute](https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-rdperp/98a6e3c3-c2a9-42cc-ad91-0d9a6c211138) 和 [Execute Result](https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-rdperp/e17375d3-cc99-43b3-8a22-192a816647b5) 完成。

## 显示性能和日志

| `--performance` | 行为 |
| --- | --- |
| `balanced`（默认） | 根据连接协商网络类型，启用 RDP 压缩，关闭壁纸和菜单动画。 |
| `low-bandwidth` | 使用低带宽网络类型，并关闭拖动时的完整窗口更新，减少重绘。 |
| `compatibility` | 使用已安装 FreeRDP 的原始显示设置。用于排查旧主机或驱动兼容性。 |

默认日志级别为 `warn`。用 `--log-level info` 查看每个应用的启动结果、连接退出状态和运行时间，用 `debug` 获取 FreeRDP 的详细诊断。指定 `--log-dir DIR` 后，共享会话写入一个权限为 `0600` 的日志，服务器拒绝启动时会记录应用序号和返回码。

## Windows 兼容范围

- 桌面会话面向启用了远程桌面服务、允许当前账户连接的 Windows 7 SP1 及更新版本，包括支持入站远程桌面的 Windows 客户端和 Windows Server。
- RemoteApp 需要服务器提供 RAIL 并已发布应用，例如 Windows Server 2008 R2 及之后版本的 RD Session Host。应用参数还需符合服务器发布策略。
- RDP 安全层由 FreeRDP 与服务器协商。Windows 7 主机应安装适用的系统更新。连接是否成功取决于两端可共同使用的 TLS/NLA 和认证配置。

[微软远程桌面主机要求](https://learn.microsoft.com/windows-server/remote/remote-desktop-services/remotepc/remote-desktop-allow-access) · [FreeRDP RemoteApp](https://github.com/FreeRDP/FreeRDP/wiki/RemoteApp) · [Debian 10 FreeRDP 手册](https://manpages.debian.org/buster/freerdp2-x11/xfreerdp.1.en.html)

## 验证

```sh
cargo test --locked --offline
```

测试覆盖 FreeRDP 2/3 启动参数、Windows UTF-16 配置导入、多个应用共用一个后端、连接配置一致性、显示参数以及日志权限。
