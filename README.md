# lanrepo — 本机构建包的局域网 F-Droid 仓库

手机上的 ObtainAPK 拉本机构建的 APK 比走 GitHub 快得多。这个文件夹只管电脑侧：
把 APK 收进一个标准 F-Droid 仓库目录，用一个静态 HTTP 服务长期对局域网开放。

上游 `fdroidserver` 2.4.5 在本机原生 Windows 上就能跑通，不需要 WSL、不需要 Docker、
不需要 fork。目录布局：

```
lanrepo/
├── docs/integration.md      给各项目看的接入说明（契约 + 一行命令 + 排错）
├── tools/lanpub/            lanpub CLI：装在 PATH 上的发布入口
├── tools/lanrepo-rs/        lanrepo：Rust 单文件（浏览器管理界面 + 托盘图标 + mDNS）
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

cargo install --path <lanrepo 目录>/tools/lanrepo-rs   # 浏览器界面 + 托盘图标（可选，但推荐）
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

## 浏览器管理界面 + 托盘图标

`lanrepo` 是这个仓库的管理前端：**一个 HTTP 服务同时干两活** —— 把 `repo/` 开放给手机
（F-Droid 索引 + APK 下载，带 Range 支持），同时在 `/` 上给出浏览器管理界面。

它是一个 **Rust 写的单文件程序**（`lanrepo.exe`，约 770 KB），没有 Python 运行时，
常驻内存十几 MB。mDNS 广播、计划任务、网卡枚举全是原生 API 实现，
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
cargo install --path <lanrepo 目录>/tools/lanrepo-rs

lanrepo tray          # 托盘图标 + 服务（常驻，推荐）
lanrepo serve         # 只起服务，前台跑（Ctrl+C 停）
lanrepo status        # 命令行看一眼仓库状态
lanrepo open          # 用默认浏览器打开管理界面
lanrepo autostart status|enable|disable|start   # 管理开机自启的 Windows 计划任务
```

或者用别名：`just tray` / `just lan tray`（父目录的 `just tray` 也一样）。

### 界面里能干什么

- **看状态**：应用数、构建数、仓库体积、索引更新时间、局域网地址（一键复制）。
- **拖 APK 进去入仓**：拖到上传区就走完整流程（aapt 预检 → 收包 → 重建索引），
  出结论 `递增` / `新包` / `重复` / `撞车`，不用切终端。
- **看应用列表**：响应式多列卡片（手机 1 列 → 宽屏 3-4 列），带搜索框，
  每个应用都有真图标、名称、包名、versionName/versionCode、体积、历史版本逐个下。
  顶栏 logo 和浏览器标签页图标就是应用自己的袋形图标。
- **地址不用背**：界面直接给出「手机端填这个地址」，旁边还有本机地址。
- **设置区**：管理界面里有个「设置」卡片，带**开机自启**开关（默认打开），
  开关直接改 Windows 计划任务 `ObtainAPK-LanRepo`，和托盘菜单里的「开机自启」
  是同一个东西，两边状态同步。
  计划任务由系统托管：托盘意外崩了会被自动拉起，也不会因为关掉终端就消失。
  手动管理用 `lanrepo autostart status|enable|disable|start`。

### 托盘图标

| 菜单项 | 作用 |
|---|---|
| 打开管理界面 | 用默认浏览器打开 `http://127.0.0.1:8080/` |
| 复制局域网地址 | 复制手机端要填的那个地址 |
| 启动 / 停止服务 | 服务就在这个进程的一个线程里，停了端口立刻释放 |
| 开机自启 | 注册成 Windows 计划任务 `ObtainAPK-LanRepo`（登录时触发，由系统托管，意外退出会被拉回来） |
| 退出 | 退出托盘，服务一起停 |

图标本身能看出状态：彩色 = 服务在跑，灰阶 = 停着。

### 几个边界

- **手机端完全不受影响**：`/index-v2.json`、`/index.xml`、`/<包名>_<vcode>.apk` 的路径
  和 caddy 时代一模一样，mDNS 广播（`_obtainapk._tcp.local`）也照旧在发，
  换成这个服务后手机不用重新配。
- **上传只接受本机请求**：局域网其它设备只能下载，不能往仓库里塞东西。
- **明文 HTTP、无鉴权**，和 caddy 时代一样，只适合内网。
- `lanrepo serve` 和旧的 `just lan serve`（caddy）共用 8080 端口，只能起一个；
  `scripts/serve.ps1` 现在优先用 `lanrepo`，没装才退回 caddy。
- **应用图标是真的**：fdroidserver 对 R8 资源混淆过的包（Flutter release 常态）
  提不出图标，lanrepo 自己兜底：解析二进制 manifest 拿图标资源 ID，查
  resources.arsc 解析成真实文件路径，从 APK 里掏出图标——位图直接透传，
  自适应图标在服务端合成（背景色 + 前景缩到 96px 出 PNG），矢量 drawable
  转成 SVG 交给浏览器渲染。结果缓存在 `icons-cache/`（懒提取，界面拉到才提），
  实在提不出来的才用首字母徽章。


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
