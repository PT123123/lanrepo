# 各仓库 `just deploy` 接入电脑端 registry

电脑端仓库（`lanrepo`）维护着一份 `desktop/catalog.json`：本机所有装在 `C:\workshop`
下的 exe、源码目录、构建产物都在里面。管理界面用它显示每个程序的**安装目录、主 exe、
进程是否正在运行、有没有开机启动项**。

各工具仓库只需要在**部署成功后补一行命令**，把自己的部署信息登记进来。登记是一次
upsert：同一个 `id` 再登记就是更新，不会重复堆积。

---

## 最终命令（这就是要抄进部署脚本的那一行）

```powershell
lanrepo register <id> --name "<显示名称>" --dir "$dest" --exe "$exe" --version $ver
```

一个真实例子（flowtary 的 `deploy_workshop.ps1` 末尾）：

```powershell
lanrepo register flowtary --name "Flowtary" --dir $dest --exe (Join-Path $dest "flowtary-$ver.exe") --version $ver --source $Root
```

**脚本里不需要写本机绝对路径、IP 或端口。** `--dir` / `--exe` 用的是部署脚本自己算出来的
`$dest` / `$exe`，`$ver` 是刚 bump 出来的版本号。换一台机器一个字都不用改。

最简形式也行 —— 只给绝对路径的 exe，目录和主程序名会自动反推：

```powershell
lanrepo register flowtary --name "Flowtary" --exe "C:\workshop\Flowtary-1.3.50\flowtary-1.3.50.exe"
```

### 参数

| 参数 | 说明 | 必填 |
|---|---|---|
| `<id>` | 稳定唯一标识，只用字母/数字/`-`/`_`/`.`，例如 `flowtary` | 是 |
| `--name` | 界面上显示的名称，不填则沿用已有值（首次登记则用 id） | 否 |
| `--dir` | 本次安装目录，例如 `C:\workshop\Flowtary-1.3.50`。会自动拆出 `root` / `prefix` / 版本 | 否 |
| `--exe` | 主程序文件名或绝对路径。绝对路径时 `--dir` 可省略 | 否 |
| `--version` | 本次部署的版本，不填则从目录尾缀推断 | 否 |
| `--source` | 源码目录 | 否 |
| `--output` | 源码构建产物的相对路径，可重复给多个 | 否 |
| `--description` | 一段说明 | 否 |
| `--tags` | 逗号分隔的标签，例如 `搜索,C++` | 否 |
| `--git` | GitHub 仓库 URL（注意不是 `--repo`） | 否 |
| `--repo-root` | 服务没起时直接写 catalog 用的仓库根，一般不用给 | 否 |
| `--port` | 服务端口，默认 8080 | 否 |
| `--direct` | 跳过 API，直接写 `desktop/catalog.json` | 否 |

只给一部分字段时，**其余字段保留原值** —— 所以首次登记写全一点，以后每轮 deploy 只传
变化的 `--dir` / `--exe` / `--version` 就够。

### 成功输出

```json
{
  "ok": true,
  "action": "updated",
  "id": "flowtary",
  "name": "Flowtary",
  "version": "1.3.50",
  "installDir": "C:\\workshop\\Flowtary-1.3.50",
  "mainExe": "C:\\workshop\\Flowtary-1.3.50\\flowtary-1.3.50.exe",
  "catalog": "D:\\Code\\obtainapk\\lanrepo\\desktop\\catalog.json"
}
```

`action` 是 `created` 表示新条目，`updated` 表示覆盖已有条目。失败时退出码非 0，
stderr 打印原因。

---

## 挂到各项目的部署脚本

登记应该**非致命**：部署本身成功了，就算登记失败也不该让 `just deploy` 变红。
日志里留个 warning 就够了。

**PowerShell（`deploy_workshop.ps1` 末尾）**

```powershell
& lanrepo register flowtary --name "Flowtary" --dir $dest --exe (Join-Path $dest "flowtary-$ver.exe") --version $ver
if ($LASTEXITCODE -ne 0) { Write-Warning '电脑端 registry 登记失败，不影响本次部署' }
```

**justfile**（Windows 下每条 recipe 行是新进程，必须把逻辑写在同一行）

```make
deploy-workshop:
  @powershell -NoProfile -ExecutionPolicy Bypass -File "{{justfile_directory()}}\tools\deploy_workshop.ps1" -Root "{{justfile_directory()}}"; if ($LASTEXITCODE -eq 0) { lanrepo register flowtary --name "Flowtary" --dir "$dest" --version "$ver" }
```

**Python（`deploy_workshop.py` 末尾）**

```python
import subprocess
subprocess.run([
    "lanrepo", "register", "flowtary", "--name", "Flowtary",
    "--dir", dest, "--exe", str(Path(dest) / f"flowtary-{ver}.exe"),
    "--version", ver,
], check=False)   # check=False：登记失败不影响 deploy
```

---

## 它到底做了什么

1. 优先 `POST http://127.0.0.1:<port>/api/desktop/register`（只接受本机请求）。
2. 服务没起时**自动降级**为直接读写仓库根下的 `desktop/catalog.json`
   （仓库根从 `%LOCALAPPDATA%\lanrepo\config.json` 解析，或用 `--repo-root` 指定）。
   所以托盘没开也能登记，`just deploy` 不会静默失败。
3. 写文件是「临时文件 + rename」，不会把 JSON 写成半截。
4. 登记只碰 `catalog.json`：不碰源码、不碰 git、不碰 GitHub、不启停任何进程。

界面上随之显示：

- **运行状态**：绿色 `● 运行中 · PID 1234` / 灰色 `○ 未运行`。服务端按 exe 完整路径
  （查询不到路径时退回进程名）匹配，5 秒缓存。
- **开机启动项**：计划任务 / 注册表 Run 键 / 启动文件夹快捷方式，命中几个列几个；
  被禁用的显示删除线。
- **版本与登记时间**：卡片上直接看到这轮部署的版本和最后一次登记时间。

---

## 直接用 HTTP（不用 CLI 时）

```bash
curl -sS -X POST http://127.0.0.1:8080/api/desktop/register \
  -H "Content-Type: application/json" \
  -d '{"id":"flowtary","name":"Flowtary","version":"1.3.50",
       "install":{"dir":"C:\\workshop\\Flowtary-1.3.50","mainExe":"flowtary-1.3.50.exe"},
       "deployedExe":"C:\\workshop\\Flowtary-1.3.50\\flowtary-1.3.50.exe"}'
```

| 状态 | 含义 |
|---|---|
| 200 | 登记成功，body 是上面那个 JSON |
| 400 | id 非法 / JSON 解析失败 / 写 catalog 失败 |
| 403 | 不是本机请求（局域网只能读） |
| 413 | 请求体超过 64 KB |

相关的只读接口：`GET /api/desktop` 返回全部条目（含运行状态和启动项）。
`POST /api/desktop/start` 可以启动 catalog 里已登记的 exe，路径必须在目录内，同样只接受本机请求。
管理界面「电脑端应用」标签页里每张卡片的**「启动」按钮是原生窗口自己拉起的**
（同一个进程内做路径校验 + spawn，不走 HTTP）；启动后会让服务端的进程快照缓存失效，
界面下一轮刷新立刻显示「运行中 / PID」。
外部程序要「调用 lanrepo 来启动」可以走 `POST /api/desktop/start`。

---

## 一次性准备（每台机器一次）

```sh
just install     # 在 lanrepo 仓库根跑：构建并铺到 C:\workshop\lanrepo-<版本>，维护 PATH
just tray        # 起托盘 + 服务；点托盘「打开管理界面」看实时状态
```

`lanrepo register` 随 `lanrepo.exe` 一起装进 PATH。注意：**已经在运行的托盘进程用的是
启动时加载的旧 exe**，装完新版后要退出托盘再 `just tray` 一次，新接口和新字段才会生效。
