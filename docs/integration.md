# 把本机构建的 APK 发布到局域网仓库

给**各个项目**看的接入说明。你（项目侧）要做的只有一件事：构建完之后跑一条
`lanpub add <你刚构建出来的 APK>`。剩下的（收包、重命名、生成 F-Droid 索引、
对局域网开放）都由仓库那边负责。

`lanpub` 是装在 PATH 上的命令，仓库位置由它自己的用户级配置记录 —— 所以
**你的项目脚本里不需要写任何本机绝对路径、IP 或端口**，换一台机器也不用重新改。

不用找文档也能查看用法：`lanpub` / `lanpub help` / `lanpub --help` 显示快速上手，
`lanpub help add` / `lanpub add --help` 显示路径示例、批量发布和预检结果说明。

---

## 一次性安装（每台机器一次，不是每个项目一次）

```sh
uv tool install <lanrepo 目录>/tools/lanpub   # 把 lanpub 装进 ~/.local/bin（已在 PATH）
lanpub config <lanrepo 目录>                  # 记下仓库根，之后所有目录都能直接敲 lanpub
lanpub init                                   # 仅首次：装 fdroidserver、建仓库密钥、写 config.yml
```

验证装好了：

```sh
lanpub --version    # lanpub 0.1.0
lanpub config       # 打印仓库根
```

换机器时只有这三行需要重跑，项目里那一行 `lanpub add …` 一个字都不用动。

---

## 每轮构建之后

在项目自己的目录里，用**相对路径**指到本轮产物：

```sh
lanpub add build/app/outputs/flutter-apk/app-release.apk
```

典型产物位置（构建完直接抄）：

| 工程类型 | 产物路径 |
|---|---|
| Flutter | `build/app/outputs/flutter-apk/app-<flavor>-release.apk` |
| Gradle / Kotlin | `app/build/outputs/apk/release/app-release.apk` |

`lanpub add` 会先做**预检**再入仓，逐行打印结论：

```
预检（APK 自带的包名/versionCode 对照仓库现有内容）：
  com.example.app  vcode=18 (1.2.0)  示例应用  [仓库当前 17]  -> 递增
==> 入仓：app-release.apk
==> 索引内容
  com.example.app  vcode=18  示例应用  (2 个版本)
索引点名的文件全在仓库里
```

四种结论：

| 结论 | 含义 | 要做什么 |
|---|---|---|
| `递增` | versionCode 比仓库里现有的大 | 什么都不用做，手机上点更新就能看到 |
| `新包` | 这个包名第一次进仓库 | 同上 |
| `重复` | 字节级完全相同的一份已在仓库里 | 正常，会被跳过，索引不变 |
| `撞车` | 同包名同 versionCode 但内容不同 | **会被拒绝**（`exit 1`）。给项目 bump versionCode 再投 |

仓库服务：`lanpub serve`（前台，默认 8080，可 `lanpub serve 8090`）。它会打印当前地址，
并广播 `_obtainapk._tcp.local`，支持自动发现的 ObtainAPK 会解析出当前 IP 和端口。
索引在每次 `add` 时重扫，**服务不用重启**。

日常推荐用托盘图标常驻（仓库那台电脑上跑一次就行）：

```sh
just tray                # 托盘图标 + 服务：点托盘开原生界面（总览 / 手机端 / 电脑端）、启停服务
```

托盘里可以随时启停服务，手机端该连哪个地址不会变 —— 索引路径
（`/index-v2.json`、`/index.xml`、`<包名>_<versionCode>.apk`）和 mDNS 广播都跟
`lanpub serve` 完全一样。你这边**不需要改任何东西**，还是照旧 `lanpub add <apk>`。

手机的应用列表也直接读取这个索引，不需要另外编辑 `list.json` 或给 ObtainAPK 写包名。
索引中的 `metadata.name/categories` 提供名称和分组，同名但不同包名的应用会分别显示。
手机启动或下拉刷新时同步，并缓存上次成功的完整结果；离线不会据此执行下架清理。

---

## 项目侧的四条契约

这四条都是 APK 自己带的属性，`lanpub` 读它们、不生成它们，所以只有你能为它们负责。

1. **versionCode 严格递增。** 这是唯一会让发布静默失效的一条。手机端判定「有没有新版」
   比的就是 versionCode；索引里的文件也按 `<包名>_<versionCode>.apk` 命名，同一个
   versionCode 重复入仓会互相覆盖。
   - Flutter：`pubspec.yaml` 里的 `version: X.Y.Z+N`，那个 `N` 就是 versionCode。
   - Gradle：`build.gradle(.kts)` 里的 `versionCode`。
   - versionName 随便写（`1.2.0`、`2026.10.17-1`、带 git sha 都行），它只做显示。
2. **applicationId 稳定且唯一。** 它是索引的 key。两个项目用同一个 applicationId，
   在仓库里就是同一个应用互相盖；fork 上游应用时必须改成自己的 id。
3. **签名要稳定。** 索引记录了每个包的签名者指纹（`signer.sha256`）。同一包名换了
   keystore，Android 会拒绝覆盖安装，只能先卸载（丢数据）。所以定一个 release keystore
   长期用，别今天投 debug 签名的、明天投 release 的。
4. **喂 universal APK，别喂 per-ABI 分包。** `flutter build apk --split-per-abi` 出来的
   几份文件 versionCode 相同，`--rename-apks` 会把它们全重命名成同一个
   `<包名>_<vcode>.apk` 互相覆盖，仓库里最后只剩一份。预检会对只含单个 ABI 的包给提示。

`lanpub` 不做的事：不 bump 你的版本号、不碰你项目的 git、不签你的 APK、不判断该发哪个包。
产物路径由你给，versionCode 由你管。

---

## 挂到各构建系统

一行就够，别写绝对路径。

**justfile**（项目自己的 justfile）

```make
publish:
	lanpub add build/app/outputs/flutter-apk/app-normal-release.apk
```

**package.json**

```json
{
  "scripts": {
    "publish:lan": "lanpub add build/app/outputs/flutter-apk/app-release.apk"
  }
}
```

**Gradle**（构建尾步挂一个 exec task）

```kotlin
tasks.register<Exec>("publishLan") {
    val apk = layout.buildDirectory.file("outputs/apk/release/app-release.apk")
    commandLine("lanpub", "add", apk.get().asFile.absolutePath)
}
```

**PowerShell / 命令行**

```powershell
lanpub add .\app\build\outputs\apk\release\app-release.apk
```

一次投多个包：`lanpub add a.apk b.apk`（会逐份预检）。

---

## 怎么确认真的生效了

按证据链一层层读回，别只看命令返回 0：

```sh
lanpub status                       # 索引里有没有这个包名、vcode 对不对、文件齐不齐
# 服务在跑的话，直接从本机拉索引（把 <IP> 换成 status 打印的那个）
curl -s http://<IP>:8080/index-v2.json | head -c 200
# 手机上：进应用点「更新」，装完用 adb 读回真实版本
adb shell dumpsys package com.example.app | grep -a versionCode
```

`lanpub status` 里那行「索引点名的文件全在仓库里」是自检：它会拿索引记录的
`file.name` 逐个查仓库目录，缺了会红字列出来。

---

## 排错

| 现象 | 原因 | 处理 |
|---|---|---|
| 预检说 `撞车` | 没 bump versionCode 就重投了 | 给项目 bump；确认内容其实一样就别再投（那是 `重复`，会跳过） |
| 预检 `递增`，但手机仍报「无更新」 | 手机没同步到这份索引（服务没起 / 地址不对 / 包名没进索引） | `lanpub status` 确认包名和 vcode 在索引里，再在手机上拉一次列表 |
| `fdroid update` 报 `is a duplicate of …, remove one!` | 仓库里留了历史同内容改名文件 | 把 `repo/*_*.apk` 里多出来的那份挪走，再 `lanpub add` |
| 你的包出现在 `archive/` | 签名校验没过：apksigner 垫片没生效，或该 APK 签名与仓库里已有的不一致 | 先 `lanpub status` 看工具链；签名不一致就把旧版从仓库清掉再重投 |
| `预检跳过：没找到 aapt` | 没设 `ANDROID_HOME` | 设好再投；这条只影响预检，不影响入仓 |
| `还没告诉 lanpub 仓库在哪` | 这台机器没做过一次性安装 | 跑上面「一次性安装」那三行 |

---

## 隐私

这个仓库对局域网明文开放、无鉴权，只在家里/公司内网用，别朝公网开。
喂进来的包会带上包名、应用名、versionName/versionCode 和 APK 本身 —— 也就是说
**局域网里任何设备都能看见你有哪些应用**，所以只在你信任的网络里跑。
