# lanrepo — 本机构建包的局域网 F-Droid 仓库

手机上的 ObtainAPK 拉本机构建的 APK 比走 GitHub 快得多。这个文件夹只管电脑侧：
把 APK 收进一个标准 F-Droid 仓库目录，用一个静态 HTTP 服务长期对局域网开放。

上游 `fdroidserver` 2.4.5 在本机原生 Windows 上就能跑通，不需要 WSL、不需要 Docker、
不需要 fork。目录布局：

```
lanrepo/
├── docs/integration.md      给各项目看的接入说明（契约 + 一行命令 + 排错）
├── tools/lanpub/            lanpub CLI：装在 PATH 上的发布入口
├── tools/apksigner-shim/    apksigner.exe 垫片（见坑 1）
├── scripts/lan-repo.ps1     实现：收包 + 建密钥 + 跑 fdroid update
├── scripts/serve.ps1        实现：caddy 静态服务
├── justfile                 本机别名：init / add / status / serve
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

## 日常

```
lanpub serve                       # 常驻：前台起 caddy，Ctrl+C 才停
lanpub add <项目>/app-release.apk  # 每次某个项目构建完跑，服务不用重启
lanpub status                      # 索引里有哪些包、versionCode、本机局域网地址
```

各项目侧怎么挂这一行、要遵守什么契约、撞车了怎么排错，都写在
**[docs/integration.md](docs/integration.md)** —— 那份文档是给别的 repo 直接看的，
这个 README 只讲仓库自身。

`just <动作>`（在本目录）或父目录的 `just lan <动作>` 是等价别名，实现同一份 `scripts/*.ps1`。
`lanpub add` 比别名多一层预检：入仓前会用 aapt 读 APK 自己的包名/versionCode，
和仓库现有内容比对后给结论（`递增`/`新包`/`重复`/`撞车`），`撞车` 直接拒绝，避免把仓库
投成 fdroid 报 duplicate 的半坏状态。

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
- 客户端「局域网优先、GitHub 兜底」那段钩子还没做（在 `lib/providers/apps_provider_install.dart`
  拼 downloadUrl 那一处 + 一个设置项）。做完之前这个仓库对手机是纯手动可加的第三方源。

## 边界

明文 HTTP、无鉴权、无访问日志——只适合家里/公司内网，别朝公网开。
`keys/storepass.txt` 是明文口令，而且 `keytool` 把它放在命令行参数上（进程列表可见）；
仓库密钥本身不签任何 APK，泄露代价是别人能伪造一个假的空索引给手机，但仍要 APK 本身签名一致才装得上。
