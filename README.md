# lanrepo — 本机构建包的局域网 F-Droid 仓库

手机上的 ObtainAPK 拉本机构建的 APK 比走 GitHub 快得多。这个文件夹只管电脑侧：
把 APK 收进一个标准 F-Droid 仓库目录，用一个静态 HTTP 服务长期对局域网开放。

上游 `fdroidserver` 2.4.5 在本机原生 Windows 上就能跑通，不需要 WSL、不需要 Docker、
不需要 fork。目录布局：

```
lanrepo/
├── docs/integration.md      给各项目看的 APK 发布接入说明（契约 + 一行命令 + 排错）
├── docs/desktop-registry.md 给各桌面项目看的 deploy 登记接入说明（电脑端 registry）
├── desktop/catalog.json     电脑端软件目录（安装目录 / exe / 源码 / 构建产物）
├── tools/lanpub/            lanpub CLI：装在 PATH 上的发布入口
├── tools/lanrepo-rs/        lanrepo：Rust 单文件（Slint 原生界面 + 托盘图标 + mDNS）
├── tools/apksigner-shim/    apksigner.exe 垫片（见坑 1）
├── scripts/lan-repo.ps1     实现：收包 + 建密钥 + 跑 fdroid update
├── scripts/serve.ps1        实现：起静态服务（有 lanrepo 就用它，否则退回 caddy）
├── scripts/mdns-responder.ps1 mDNS 响应器（caddy 老路才用；lanrepo 内置了 mDNS）
├── justfile                 本机别名：init / add / status / serve / tray
├── config.yml               init 生成，指向 SDK / apksigner / repo_pubkey（不进 git）
├── repo/                    仓库本体：APK + index.xml + index-v2.json（web 根，不进 git）
├── keys/                    仓库签名密钥 + 口令（不进 git）
└── archive/                 fdroidserver 判成签名无效的包会挪到这里
```

## 一次性装好

```sh
uv tool install <lanrepo 目录>/tools/lanpub   # 把发布命令装进 ~/.local/bin（已在 PATH）
lanpub config <lanrepo 目录>                  # 记下仓库根，之后任何目录都能直接敲 lanpub
lanpub init                                   # 建仓库密钥、写 config.yml、装 fdroidserver
```

`lanrepo` 本体（原生界面 + 托盘）装到 `C:\workshop\lanrepo-<版本>\lanrepo.exe`，
和本机其它应用同一套约定（版本化目录、exe 内嵌版本 == 目录名）。在仓库根跑：

```sh
just install     # cargo build --release → 拷进 C:\workshop\lanrepo-<版本> → 维护用户 PATH
```

## 日常

```
lanpub serve                       # 常驻：前台起服务，Ctrl+C 才停
lanpub add <项目>/app-release.apk  # 每次某个项目构建完跑，服务不用重启
lanpub status                      # 索引里有哪些包、versionCode、本机局域网地址
lanpub help                        # 快速上手：首次配置、发布 APK、项目接入
lanpub help add                    # add 详细用法、路径示例和预检说明

just tray                          # 托盘图标 + 服务（常驻后台，推荐日常用这个）
```

各项目侧怎么挂这一行、要遵守什么契约、撞车了怎么排错，都写在
**[docs/integration.md](docs/integration.md)** —— 那份文档是给别的 repo 直接看的，
这个 README 只讲仓库自身。

`just <动作>`（在本目录）或父目录的 `just lan <动作>` 是等价别名，实现同一份 `scripts/*.ps1`。
`lanpub add` 比别名多一层预检：入仓前会用 aapt 读 APK 自己的包名/versionCode，
和仓库现有内容比对后给结论（`递增`/`新包`/`重复`/`撞车`），`撞车` 直接拒绝，避免把仓库
投成 fdroid 报 duplicate 的半坏状态。

## 原生管理界面 + 托盘图标

`lanrepo` 是这个仓库的管理前端：**一个 HTTP 服务同时干两活** —— 把 `repo/` 开放给手机
（F-Droid 索引 + APK 下载，带 Range 支持），再加一个**原生桌面窗口**管仓库。

界面是 **Slint 写的原生窗口**，没有 webview、没有 JS、没有 HTML 资源：
`ui/app.slint` 在编译期被 slint-build 编成 Rust，运行时只靠 winit + 软件渲染器
（不带 OpenGL / 不开 GPU 进程）。窗口是**用完即走**的独立进程：

- 常驻的只有托盘那一个进程，界面没打开时它不占窗口和渲染相关的内存；
- 托盘点「打开管理界面」→ 起一个 `lanrepo win` 子进程画窗口；
- 关掉窗口进程就退出，内存全还给系统；
- 同一个窗口只允许开一个（命名互斥体），重复点托盘不会叠出一堆窗口。

它是一个 **Rust 写的单文件程序**（`lanrepo.exe`，约 8 MB —— 界面用 Slint 静态编进去，
磁盘上大一点，换来运行时不需要 webview / JS 引擎），没有 Python 运行时，
常驻（只有托盘、窗口没开）内存约 10 MB，开窗口时约 30 MB，关窗立刻回收。
mDNS 广播、计划任务、网卡枚举全是原生 API 实现，
不额外拉起 `pythonw` 或 `powershell.exe` 子进程。

**没有控制台黑框**：编译成 GUI 子系统，计划任务登录拉起、看门狗每 5 分钟
巡检都不弹窗口。从终端里敲 `lanrepo status` 等子命令照样能看输出
（进程会自己接到父控制台上），重定向和管道也不受影响。

**exe 自带图标和版本信息**：用的就是安卓端 ObtainAPK 的启动图标
（源文件 `tools/lanrepo-rs/assets/source_icon.png`，由安卓工程的
`ic_launcher_foreground.png` 按桌面渲染比例合成），资源管理器、任务管理器里
和手机上的应用一眼对应，进程显示名是「lanrepo — ObtainAPK 局域网仓库」。
托盘图标也是同一张图，`assets/make_icon.py` 从源图生成 ico 和托盘用的
raw RGBA，`build.rs` 经 winresource 嵌入。

```sh
just install          # 构建并装到 C:\workshop\lanrepo-<版本>，维护 PATH

lanrepo tray          # 托盘图标 + 服务（常驻，推荐）
lanrepo serve         # 只起服务，前台跑（Ctrl+C 停）
lanrepo status        # 命令行看一眼仓库状态
lanrepo win           # 起原生管理界面（独立进程，关窗即退；open 是它的别名）
lanrepo autostart status|enable|disable|start   # 管理开机自启（计划任务）
```

`lanrepo` 命令之所以还能直接敲，是因为 `just install` 把
`C:\workshop\lanrepo-<版本>` 写进了用户 PATH；仓库里的 `just tray / ui / status-ui`
不依赖 PATH，它们用 `scripts/lanrepo-exe.ps1` 解析版本号最高的那份。

或者用别名：`just tray` / `just lan tray`（父目录的 `just tray` 也一样）。

### 界面里能干什么

- **电脑端应用做首页**：`desktop/catalog.json` 里维护的桌面项目双列卡片展示。
  每张卡有**真实 exe 图标**、名称、版本、包名、说明、**运行状态（含 PID）**；
  没在跑的已部署软件右侧有**「启动」**按钮（已在跑的直接显示「运行中 · PID」）。
  点卡片进入**详情页**：大图标、完整说明、运行状态、开机启动项、最近更新时间、
  主程序与安装目录（可复制 / 在资源管理器里定位）。
  同一系列的不同版本（如 Anki Qt / Anki GPUI、TMOP / TMOP Slint / TMOP NSH）
  合并成一张卡：有已部署版本时只展示它，其余收在卡片的**「查看其他版本」**里。
- **手机端应用**：同样双列卡片，**从 APK 里抠出的真实图标**、名称、版本、体积、架构、
  历史版本数；点卡片进详情页可看完整包信息、复制包名、定位 APK 文件。
- **顶部工具条**：设置、刷新（都带图标 + 文字），服务状态实时显示。
  设置是**独立页面**：开机自启开关、局域网地址（可复制）、仓库目录、自动发现提示；
  电脑端列表支持**自定义 / 名称 / 最近更新**排序、**隐藏未安装**开关，以及单独的
  **电脑端排序**页面（↑ ↓ 调整自定义顺序、恢复默认）。
- **列表文字缓存**：托盘在后台维护 `%LOCALAPPDATA%\lanrepo\ui-cache.json`，
  点开界面先用缓存文字秒画列表，图标与实时状态再由后台补齐。
- **运行状态实时刷新**：按 exe 完整路径匹配进程，并扫计划任务 / 注册表 Run 键 /
  启动文件夹；界面开着时每 10 秒重扫一次，别人在别处关掉了也能看到变化。
- **开机自启**开关直接改 Windows 计划任务 `ObtainAPK-LanRepo`，和托盘菜单里的
  「开机自启」是同一个东西，两边状态同步。
  计划任务由系统托管：托盘意外崩了会被自动拉起，也不会因为关掉终端就消失。
  手动管理用 `lanrepo autostart status|enable|disable|start`。
- 各桌面项目在 `just deploy` 末尾跑一行 `lanrepo register ...` 就能把自己的部署信息
  登记进来，详见 **[docs/desktop-registry.md](docs/desktop-registry.md)**。

### 电脑端软件目录

`desktop/catalog.json` 是运行时读的，不编进 exe：改完重开界面就生效，不用重新构建。
条目长这样：

```json
{
  "id": "tmop",
  "name": "TMOP",
  "description": "Windows 系统监视器，中文界面，Rust + Slint。",
  "tags": ["系统工具", "Rust", "Slint"],
  "repo": "https://github.com/PT123123/tmop",
  "install": {
    "root": "C:\\workshop",
    "prefix": "tmop",
    "mainExe": "TMOP-windows-x64.exe"
  },
  "source": "%USERPROFILE%\\Desktop\\project\\tmop",
  "outputs": ["target\\release\\tmop.exe"]
}
```

- `install.root` + `install.prefix`：在 workshop 下找 `<prefix>-<版本>`，取版本号最大的一份；
  目录名里的版本会显示在卡片上，`mainExe` 支持 `{version}` 占位
  （例如 `flowtary-{version}.exe`、`quire-gpui-{version}.exe`）。
- 固定安装目录用 `install.dir`，例如 anki-qt 的 `%LOCALAPPDATA%\\Programs\\anki-qt`。
- `source` 是源码目录；`outputs` 是相对源码的构建产物路径，只显示真实存在的文件。
- 支持 `%USERPROFILE%`、`%LOCALAPPDATA%` 环境变量；`mainExe` 找不到时不会乱猜主程序。

接口是 `GET /api/desktop`；界面是本机进程直接读这些数据，
「定位」「启动」「开机自启」也都在本机进程里做，不走 HTTP。

### 托盘图标

| 菜单项 | 作用 |
|---|---|
| 打开管理界面 | 起一个 `lanrepo win` 进程画原生窗口，关窗即退（不开浏览器） |
| 复制局域网地址 | 复制手机端要填的那个地址 |
| 开机自启 | 注册成 Windows 计划任务 `ObtainAPK-LanRepo`（登录时触发，由系统托管，意外退出会被拉回来） |
| 退出 | 退出托盘，服务一起停 |

图标本身能看出状态：彩色 = 服务在跑，灰阶 = 停着。

### 几个边界

- **手机端完全不受影响**：`/index-v2.json`、`/index.xml`、`/<包名>_<vcode>.apk` 的路径
  和 caddy 时代一模一样，mDNS 广播（`_obtainapk._tcp.local`）也照旧在发，
  换成这个服务后手机不用重新配。
- **管理界面不再经过浏览器**：`/` 和 `/static/*` 已经下线，局域网里只有仓库文件可下载，
  管理界面是本机托盘起的原生窗口（`lanrepo win`）。
- **明文 HTTP、无鉴权**，和 caddy 时代一样，只适合内网。
- `lanrepo serve` 和旧的 `just lan serve`（caddy）共用 8080 端口，只能起一个；
  `scripts/serve.ps1` 现在优先用 `lanrepo`，没装才退回 caddy。
- **应用图标解析还在**（`src/apkicon.rs`）：fdroidserver 对 R8 资源混淆过的包
  （Flutter release 常态）提不出图标，lanrepo 自己能兜底：解析二进制 manifest 拿图标
  资源 ID，查 resources.arsc 解析成真实文件路径，从 APK 里掏出图标。
  命令行 `lanrepo icontest <apk>` 可以直接验证解析结果；
  管理界面直接复用这套解析结果显示 APK 真实图标（电脑端 exe 图标走 `src/exeicon.rs`
  的 Win32 `PrivateExtractIconsW` + GDI），抠不出来时才回退到首字母色块 / 显示器图标。


## 三个 Windows 专属的坑

都是配置/环境级，没改上游一行代码。

1. **`apksigner` 发现不了**。`fdroidserver/common.py` 的 `find_apksigner()` 只 stat 无扩展名的
   `<build-tools>/<版本>/apksigner`，Windows 上那文件叫 `apksigner.bat`；而且它起子进程不带
   shell，`.bat` 根本 exec 不动。没有 apksigner 就退回 jarsigner，而 jarsigner 只看 v1 签名，
   现代 APK 常常只有 v2/v3 → 被判 invalid signature 扔进 `archive/`。
   解法：`tools/apksigner-shim` 装成一个真的 `apksigner.exe`（转发 `java -jar
   <build-tools>/<版本>/lib/apksigner.jar`），`config.yml` 里 `apksigner:` 指过去
   —— `find_apksigner()` 第一优先级就是 config，连 PATH 都不用改。
2. **中文 Windows 的 GBK 输出**。jarsigner / apksigner 的 stderr 是 GBK，fdroidserver 按 utf-8
   硬解，直接 `'utf-8' codec can't decode byte 0xd3` 抛异常，然后照样判成签名无效。
   解法：`JAVA_TOOL_OPTIONS=-Duser.language=en -Duser.country=US`。脚本只在这次调用内设、
   不设全局环境变量，免得影响其它 Java 程序的输出语言。JDK 17 不认 `-Dstdout.encoding`
   （那是 18+ 才有的），别用那个。
3. **`--nosign` 仍然要 `repo_pubkey`**。`index.py` 的 `extract_pubkey()` 没公钥就抛，而
   `fdroid init` 自己的 SDK 校验在本机上过不去。解法：keytool 建一个 PKCS12（`-storetype BKS`
   不可用，缺 BouncyCastle），`-exportcert` 出来 der，hex 写进 `config.yml`。
   Obtainium 完全不验仓库签名，公钥内容无所谓，所以不需要真签名链、不需要 `fdroid signindex`。

## 手机端

- ObtainAPK 的近端来源会通过 `_obtainapk._tcp.local` 自动发现 `lanpub serve` 的地址；
  设置里填了固定地址时则使用固定地址。
- 手机应用列表直接来自仓库的 `index-v2.json`（兼容 `index.xml`），包名、名称、版本和
  分组都取自索引，不再维护另一份 `list.json`。`lanpub add` 更新索引后，手机启动或下拉刷新
  即可发现新包，无需重启服务。手机缓存最后一次成功的完整列表；离线只读缓存，不回退到内置
  列表或 GitHub。在线确认下架后，仅移除未安装的仓库条目，保留已安装的应用。

- 索引收录了哪个包名，那条应用就归这个仓库管：更新检查、下载直链、名称和分组一律以索引为
  准。哪怕手机上这条当初是手动挂到 GitHub 的（obtainAPK 自己就是这种），下一次同步也会被
  收回局域网库里，不再去 GitHub 找不存在的版本。GitHub 库因此只剩仓库没收的应用。
- 抽屉里的「局域网库 / GitHub 库」按上面的归属划分。顶部的分组标签只列当前这一库里应用实际
  带着的标签，不会出现点了没结果的死标签（局域网库是 `lanrepo`，GitHub 库是 `mine`/`open`）。
- 有待更新的应用会顶到列表最前面（设置里的「置顶待更新」，默认开）；用户自己钉住的应用仍在其之上。

- `repo/` 就是 web 根，所以库地址填 `http://<本机局域网 IP>:8080`。
  手机端解析器（`obtainium/lib/app_sources/fdroidrepo.dart`）会依次试 `<url>/index-v2.json`、
  `<url>/index.xml`，直接指到本目录就命中第一个。
- 这个源不会自动选中（`fdroidrepo.dart:72` 的 `neverAutoSelect = true`）。加应用时要在
  「源」里手动挑 *F-Droid 仓库*，URL 填仓库根，再在 `appIdOrName` 里填包名；或者选好源后
  把搜索框留空，列表会列出仓库里所有包，点一下自动带上 `?appId=`。
- 地址别用 `.local`。Android 上 mDNS 发现走 `NsdManager`，但 HTTP URL 解析走 `getaddrinfo`，
  不保证能解出 `.local`；用路由器绑定 DHCP 静态租约拿固定 IP。
- 服务必须起在 Windows 侧。WSL2 是 NAT 模式，局域网其它设备访问不到 WSL 内的端口。
- 已核对过产出的 `index.xml` / `index-v2.json` 字段和手机端解析器对得上：v1 的
  `<version>` / `<versioncode>` / `<apkname>` / `<nativecode>` / `<added>`，v2 的
  `manifest.versionName|versionCode`、`nativecode`、`file.name`、`metadata.name` 的
  `{"en-US": ...}` locale map。
- 关闭远端来源时，客户端直接从局域网仓库检查和下载；缺包或连接失败会明确报错，不会
  偷跑远端。应用列表同步与来源开关独立，始终以此仓库索引为准。

## 边界

明文 HTTP、无鉴权、无访问日志——只适合家里/公司内网，别朝公网开。
`keys/storepass.txt` 是明文口令，而且 `keytool` 把它放在命令行参数上（进程列表可见）；
仓库密钥本身不签任何 APK，泄露代价是别人能伪造一个假的空索引给手机，但仍要 APK 本身签名一致才装得上。
