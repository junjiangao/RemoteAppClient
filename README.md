# RemoteAppClient

RemoteAppClient 面向 Linux 上的 Windows 远程桌面和 RemoteApp。主分支开发自研 Rust RDP 栈，目标是完全接管连接、认证、显示和输入。上一版 FreeRDP 实现保存在 [legacy-freerdp](https://github.com/junjiangao/RemoteAppClient/tree/legacy-freerdp)。

## 自研远程桌面

```sh
remoteapp-client connect rds.example.net --native --user 'CONTOSO\alice' \
  --ca-file ./rdp-ca.pem --size 1280x800 --bpp 32
```

桌面窗口使用 X11 或 XWayland，需要有效的 `DISPLAY` 和 `libX11.so.6`（Debian 的 `libx11-6`）。服务器证书由系统信任库验证，内部 CA 可通过 `--ca-file` 提供。指定账号后在终端输入密码，也可用 `--password-stdin`。关闭窗口即可断开连接。

渲染器支持 15、16、24 和 32 位色的位图更新，包含慢路径、快速路径分片、Interleaved RLE 和 32 位无损平面压缩。客户端将位图合成到帧缓冲，只提交网络更新影响的矩形。窗口再次显露时从本地帧缓冲重绘。服务端支持刷新请求时，客户端在激活后请求整个桌面的初始画面。位图格式见 [MS-RDPBCGR Bitmap Data](https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-rdpbcgr/84a3d4d2-5523-4e49-9a48-33952c559485)。

键盘通过 XKB 物理键位发送扫描码，字符由 Windows 会话的键盘布局解释。可用 `--kbd` 指定服务器布局。支持常见组合键、数字键盘和扩展导航键。鼠标支持点击、拖动和竖向滚轮，横向滚轮与侧键按服务端能力协商启用。窗口失焦时释放已按下的输入，重新聚焦时同步锁定键并恢复仍按着的修饰键。

绘图 Orders、RDPEGFX 和桌面动态调整大小仍在开发。用于自研桌面连接的服务端须提供基础位图输出，并直接返回 `STATUS_VALID_CLIENT`。

## 自研 RDP 连接测试

`probe` 命令直接连到服务器，按微软 [MS-RDPBCGR](https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-rdpbcgr/023f1e69-cfe8-4ee6-9ee0-7e759fb4e4ee) 规范执行连接测试。默认端口为 3389。此命令可在没有 FreeRDP 和图形环境的系统上运行。

```sh
remoteapp-client probe rds.example.net
remoteapp-client probe rds.example.net --tls --ca-file ./rdp-ca.pem
remoteapp-client probe rds.example.net --active
remoteapp-client probe rds.example.net --active --launch calc --launch notepad --args 'C:\Notes.txt'
remoteapp-client probe rds.example.net --active --path 'C:\Program Files\Tools\Viewer.exe' --args '"D:\Docs\报告 1.pdf"'
```

路径由 Windows 服务端解析。程序须符合 RDS 发布策略和远端账户的执行权限。

| 选项 | 测试范围 |
| --- | --- |
| 默认 | TPKT/X.224 和安全协议协商，包括服务端拒绝原因。 |
| `--tls` | TLS 1.2 或更新版本，校验证书信任链和服务器 DNS 名称或 IP 地址。支持选择 CredSSP 的服务器，完成 TLS 握手后结束。 |
| `--mcs` | 在允许 TLS 登录的服务器上交换 MCS/GCC 基础设置，加入用户通道和全局通道。 |
| `--active` | 完成基础能力交换和会话激活。没有指定账号时使用 TLS 直连。指定账号时使用 CredSSP/NLA。服务器当前须直接返回 `STATUS_VALID_CLIENT`。 |
| `--user USER` / `--domain DOMAIN` | 登录 Windows 账号。也可把账号写为 `DOMAIN\username`。首次连接在终端输入密码。 |
| `--password-stdin` | 为首次连接从标准输入读取一行密码，适合由脚本或密码管理器通过管道传入。 |
| `--launch APP` / `--app APP` | 配合 `--active` 测试 RAIL 应用启动请求。可重复指定应用。输出每个请求的服务端返回码。 |
| `--path EXE` | 指定 Windows 服务端的绝对程序路径，支持盘符路径和 UNC 路径，可与别名混用。 |
| `--args ARGS` / `--app-args ARGS` | 为前一个应用指定 Windows 命令行。 |
| `--workdir DIR` / `--app-workdir DIR` | 为前一个应用指定 Windows 工作目录，最多 260 个 UTF-16 代码单元。 |
| `--keep-alive` | 保持测试连接和应用启动队列，可先建立空会话。后续命令可用相同地址和 CA 配置，向已有连接提交单个或多个应用。服务端返回码由持有连接的进程输出。 |
| `--render` | 用 X11 或 XWayland 显示独立的 RemoteApp 窗口。用于 `probe --active` 和 `open --native`，自动启用 `--keep-alive`。 |
| `--keepalive-idle SECONDS` | TCP 开始探测前的空闲时间，默认 30 秒。 |
| `--keepalive-interval SECONDS` | 连续未收到回应时的 TCP 探测间隔，默认 10 秒。 |
| `--keepalive-probes COUNT` | 判定对端无响应前容许的连续失败探测次数，默认 3 次。 |
| `--close-window ID` | 向已有自研会话提交单窗口关闭请求。使用会话日志中 `RAIL window … created` 的 ID，接受十进制或 `0x` 十六进制。 |
| `--window-info` | 由持有自研 RemoteApp 会话的进程记录变化的窗口坐标、大小、客户区、调整边距及可见区域。可在 `probe --active` 启动 RemoteApp 或 `open --native` 时指定。 |
| `--ca-file FILE` | 为 TLS 连接使用指定的 PEM CA 证书文件。默认使用系统 CA。提交关闭请求时使用与会话相同的 CA 配置。 |
| `--connect-timeout SECONDS` | 每次建立连接的总时限，覆盖 DNS、TCP、TLS 和所选协议阶段，默认 10 秒。 |
| `--response-timeout SECONDS` | 每个 RAIL 启动请求从发送到收到回执的总时限，默认 10 秒。 |
| `--retries COUNT` | 建立连接时遇到暂时性传输故障的额外重试次数，默认 2 次，可设为 0–5。退避从 250 毫秒起逐次翻倍，最多 2 秒。 |

### 客户端协商参数

| xfreerdp3 选项 | 自研客户端选项 | 用法 |
| --- | --- | --- |
| `/size:1280x800` | `--size 1280x800` | 请求远程桌面尺寸，默认 `1024x768`。 |
| `/bpp:32` | `--bpp 32` | 请求色深，可选 `8`、`15`、`16`、`24`、`32`，默认 `16`。 |
| `/kbd:layout:0x0407` | `--kbd de` | 声明 Windows 键盘布局，接受 `us`、`uk`、`de`、`fr`、`ja`、`zh-cn`、`ru`，也接受十进制或 `0x` 布局 ID。默认 `us`。 |
| `/network:wan` | `--network wan` | 声明连接类型，支持 `modem`、`broadband-low`、`satellite`、`broadband-high`、`wan`、`lan`。 |
| `/client-hostname:WorkLinux` | `--client-hostname WorkLinux` | 声明客户端名称，最长 15 个 UTF-16 代码单元。 |
| `+wallpaper`、`+window-drag`、`+menu-anims`、`+themes`、`+fonts` | `--wallpaper`、`--full-window-drag`、`--menu-animation`、`--themes`、`--font-smoothing` | 每项接受 `on` 或 `off`，发送给服务端作为显示效果偏好。 |
| `/app:program:...,cmd:...,workdir:...` | `--app PROGRAM --args ARGS --workdir DIR` | 将命令行和工作目录绑定到该应用。 |

尺寸、色深、键盘布局、连接类型和客户端名称可用于 `probe --mcs`、`probe --active` 和 `open --native`。`--performance` 和各项显示效果开关可用于 `probe --active` 和 `open --native`。先选 `balanced`（默认，关闭壁纸、拖动时显示窗口内容和菜单动画）、`low-bandwidth`（额外关闭主题），或 `compatibility`（清除性能标志），再用 `on` 或 `off` 覆盖各项。激活日志显示服务端确认的尺寸和色深。

参见 [xfreerdp3 手册](https://manpages.debian.org/testing/freerdp3-x11/xfreerdp3.1.en.html)。

以下两个命令可在不同终端执行。第一个进程保持连接，第二个向同一会话提交请求。

```sh
remoteapp-client probe rds.example.net --active --keep-alive --user 'CONTOSO\alice' \
  --size 1600x900 --bpp 32 --kbd zh-cn --network wan --performance low-bandwidth
remoteapp-client probe rds.example.net --active --keep-alive --user 'CONTOSO\alice' \
  --path 'C:\Windows\System32\notepad.exe' --args 'C:\Notes.txt' --workdir 'C:\Windows'
remoteapp-client probe rds.example.net --close-window 0x32 --user 'CONTOSO\alice'
```

追加应用时可以省略协商参数，沿用现有会话的配置。如果显式指定任意协商或性能选项，整套配置必须与建立会话时相同。关闭窗口时也要使用建立会话时的账号和 CA 配置。

排查应用窗口裁剪时，可在启动持有会话的命令中加入 `--window-info`。日志按 RAIL 窗口 ID 输出坐标和边界变化，并列出每组矩形的总数及前四个坐标。日志可用于对照服务端截图与窗口可见区域。

安全协议拒绝、证书校验失败和无效报文会立即结束。RAIL 请求发出后发生连接故障或回执超时，日志标记该请求为 `outcome unknown`，未发送的队列请求为 `not sent`。这条连接随后结束，避免再次发送可能已经在服务端执行的启动请求。共享测试连接启用 TCP keepalive 来检测无响应的对端。

持续连接的空闲期独立于握手和单请求时限。TCP 参数在创建会话时生效。队列批次处理完即删除，客户端空闲时等待网络或新任务事件。Windows 服务端的会话时限仍由 RDS 策略决定，服务端报告空闲或活动时限时会显示具体原因。

默认配置下，完全无回应的空闲 TCP 连接通常约在 60 秒后被内核判定失联。正常回应探测的连接可以持续保持，客户端没有固定的会话到期时间。

测试模式可验证服务端的启动回执，以及慢路径或快速路径 Orders Update 中的 RAIL 窗口创建和删除事件。关闭确认以服务端的删除事件为准。自研直连使用 OpenSSL 提供 TLS 和密码学原语，RDP、CredSSP 与 NTLMv2 协议由 Rust 实现。RDS 许可证申请和 RD Gateway 仍在开发中。默认的 `connect`、`app` 和普通 `open` 使用兼容后端。

### 自研 RemoteApp 独立窗口

先在图形会话的终端启动一个应用，再从其他终端按需追加。追加也可重复指定 `--launch`，一次提交多个应用。

```sh
remoteapp-client probe rds.example.net --active --render --user 'CONTOSO\alice' --bpp 32 \
  --launch calc
remoteapp-client probe rds.example.net --active --keep-alive --user 'CONTOSO\alice' \
  --launch notepad --args 'C:\Notes.txt'
```

也可用 `remoteapp-client open Viewer.rdp --native --render` 建立带窗口的会话。如果使用 `--ca-file`，后续命令也应指定同一文件。首次启动时决定是否启用窗口显示。已有无界面会话时，结束该会话后再使用 `--render` 启动。

每个窗口独立接收键盘、鼠标和关闭请求。客户端按远端位置和可见区域从共享帧缓冲绘制窗口，应用之间共用一次 RDP 登录。关闭单个应用后，会话可继续接收新请求。持有会话的进程需要有效的 `DISPLAY` 和 `libX11.so.6`，服务端需要支持 RAIL 和 15、16、24 或 32 位色的基础位图输出。透明边缘和本地窗口管理器发起的移动、缩放仍在开发。

在支持 EWMH 的 X11/XWayland 桌面上，每个远端主窗口使用独立的任务栏身份。服务端提供窗口图标时，任务栏使用 Windows 应用自己的图标，并随窗口更新。没有图标时由桌面提供默认图标。普通从属窗口和工具窗口跳过任务栏，Windows 显式标记为任务栏窗口的除外。

### 从 .rdp 文件启动自研 RemoteApp

保存为 `Viewer.rdp`，支持 UTF-8 和带 BOM 的 UTF-16。程序字段直接填写远端路径或 `||发布别名`，参数字段使用 Windows 命令行语法。带空格的参数可以在参数字段中加双引号。

```text
full address:s:rds.example.net
username:s:CONTOSO\alice
remoteapplicationmode:i:1
remoteapplicationprogram:s:C:\Program Files\Tools\Viewer.exe
remoteapplicationcmdline:s:"D:\Docs\报告 1.pdf" --mode=preview
shell working directory:s:D:\Docs
```

```sh
remoteapp-client open Viewer.rdp --native --keep-alive
remoteapp-client open Editor.rdp Player.rdp --native --keep-alive
remoteapp-client probe rds.example.net --active --keep-alive --user 'CONTOSO\alice'
```

同一批文件应使用相同的服务器、端口和账号。带 `--keep-alive` 的文件启动可复用相同端点、账号及 CA 配置的 `probe` 或 `open --native` 会话。追加请求复用已认证的会话，由首个进程处理，无需再次输入密码。

账号登录需要服务端允许 NTLMv2，并支持带随机数绑定的 CredSSP v5 或更新版本。公网或企业证书通过系统 CA 验证，也可用 `--ca-file` 指定受信的内部 CA。密码通过终端或标准输入提供。自研入口支持直连，包含 RD Gateway 或连接代理路由的文件需要兼容后端。

## 安装

| Linux 环境 | 后端包 | 可执行文件 |
| --- | --- | --- |
| Debian 10 / 11 / 12 | `freerdp2-x11` | `xfreerdp` |
| Debian 13 | `freerdp3-x11` | `xfreerdp3` |
| 其他发行版 | FreeRDP 2.x 或 3.x 的 X11 客户端 | `xfreerdp` 或 `xfreerdp3` |

发行版 FreeRDP 可用于完整桌面和 `--standalone` 单应用。共享会话使用下文的 `xfreerdp-remoteapp` 后端。Debian 10 的软件包已归档。

构建需要 Rust 1.63 或更新版本、系统链接器和 OpenSSL 开发库（Debian 上为 `libssl-dev`）。项目无第三方 Rust 依赖，可离线构建。部署到 Debian 10 时，在 Debian 10 构建环境中编译，以链接 glibc 2.28 和 OpenSSL 1.1.1。证书默认验证使用系统 CA 包（Debian 上为 `ca-certificates`）。

```sh
cargo build --release --locked --offline
install -Dm755 target/release/remoteapp-client ~/.local/bin/remoteapp-client
~/.local/bin/remoteapp-client doctor
```

以下示例假定 `~/.local/bin` 已加入 `PATH`。如需选定后端，可设置 `REMOTEAPP_FREERDP=/absolute/path/to/xfreerdp`。

## 连接

```sh
# 完整 Windows 桌面
remoteapp-client connect pc.example.net --user 'CONTOSO\alice' --size 1280x800

# 使用发行版 FreeRDP 打开单个应用
remoteapp-client app rds.example.net calc -u alice --standalone

# 打开从 RD Web 或微软客户端取得的连接文件
remoteapp-client open ./PublishedApp.rdp

# 使用 RD Gateway，要求证书校验通过
remoteapp-client connect pc.example.net --gateway rdgw.example.net --cert strict
```

`connect` 支持主机名、IPv4 和 IPv6，也可用 `host:port` 或 `[IPv6]:port` 指定端口。RemoteApp 名称使用服务器实际配置的发布别名，可用 `--app-args` 传入服务器允许的应用参数。通过 RD Connection Broker 连接时，优先使用 RD Web 导出的配置，也可通过 `--load-balance-info` 传入发布集合的路由令牌。桌面会话支持 `--fullscreen`、`--windowed` 和 `--size`。用 `remoteapp-client --help` 查看完整参数。

`open` 读取 UTF-8 或带 BOM 的 UTF-16 配置，导入地址、账号、域、应用、桌面尺寸、网关和连接代理路由信息。密码、设备重定向、证书策略以及 FreeRDP 专有选项由本机客户端策略决定。剪贴板默认关闭，可用 `--clipboard` 对当前会话开启。密码交互由 FreeRDP 处理。证书默认由 FreeRDP 交互确认，也可用 `--cert strict` 拒绝未验证证书，或用 `--cert tofu` 记录首次信任。

## 单独或批量启动 RemoteApp 并共享会话

```sh
# 在一个终端首次启动
remoteapp-client app rds.example.net calc -u alice

# 在另一个终端随时追加一个或多个应用
remoteapp-client app rds.example.net notepad -u alice --args 'C:\Notes.txt'
remoteapp-client app rds.example.net --path 'C:\Program Files\Tools\Viewer.exe' -u alice
remoteapp-client app rds.example.net paint wordpad -u alice

# 用 .rdp 保存服务器、账号和路由，也可以打开应用自带的 .rdp
remoteapp-client app --profile ./Work.rdp calc notepad
remoteapp-client open ./Calculator.rdp './Text Editor.rdp'
```

首次命令在当前终端建立 RDP 会话并处理认证。后续命令按服务器、账号、网关、连接代理路由和本地 X11 显示环境匹配会话，提交启动请求后返回。首次命令跟随会话运行。多个 `.rdp` 文件在同一次打开时需使用相同的连接设置。应用以独立窗口运行，服务器拒绝某个应用后会继续处理队列。会话断开时该会话内的窗口会一起关闭。

`app` 接受发布别名和 Windows 路径，普通别名自动加上 `||`。用 `--path` 显式提交远端盘符路径或 UNC 路径。Windows 服务端会按发布名单、应用参数规则和运行账户权限决定是否允许执行。用 `-u`、`-d`、`-g` 指定账号、域和网关。`--args` 接收前一个应用的 Windows 命令行字符串。`connect --app` 与 `--app-args` 写法仍可使用。剪贴板、性能和日志选项由首次连接确定，应用实际是否启动请查看会话日志。

### 构建共享会话后端

共享模式需要重新构建带 RAIL 启动队列扩展的 FreeRDP X11 后端。下例使用 FreeRDP 2.11.7，适用于 Debian 10，也可使用已验证的 FreeRDP 3.15.0 源码。升级时请重新解压一份干净的 [FreeRDP 源码](https://github.com/FreeRDP/FreeRDP/releases)。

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
ln -sfn "$backend" "$HOME/.local/bin/xfreerdp-remoteapp"
remoteapp-client doctor
```

也可用 `REMOTEAPP_FREERDP` 指定编译后的可执行文件。应用启动由微软 [RAIL Client Execute](https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-rdperp/98a6e3c3-c2a9-42cc-ad91-0d9a6c211138) 和 [Execute Result](https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-rdperp/e17375d3-cc99-43b3-8a22-192a816647b5) 完成。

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

测试覆盖 FreeRDP 2/3 启动参数、Windows UTF-16 配置导入、并发首次启动、后续单独和批量提交、连接配置一致性、显示参数以及日志权限。
