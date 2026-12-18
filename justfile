# 局域网 F-Droid 仓库的入口层。实现全在 scripts/*.ps1，这里只留一行调用。
# 从项目根走：just lan init / just lan add <apk> / just lan serve / just lan tray

set shell := ["powershell.exe", "-NoProfile", "-Command"]

PORT := "8080"

# 构建并铺到 C:\workshop\lanrepo-<版本>（版本取自 tools/lanrepo-rs/Cargo.toml），同时维护用户 PATH
install:
	powershell -NoProfile -ExecutionPolicy Bypass -File "{{justfile_directory()}}/scripts/install-lanrepo.ps1"

# 看索引内容、仓库状态、本机地址
default: status

status:
	& "{{justfile_directory()}}/scripts/lan-repo.ps1" -Action status; if ($LASTEXITCODE) { exit $LASTEXITCODE }

# 一次性：装 fdroidserver + apksigner 垫片，建仓库密钥，写 config.yml
init:
	& "{{justfile_directory()}}/scripts/lan-repo.ps1" -Action init; if ($LASTEXITCODE) { exit $LASTEXITCODE }

# 收包并重建索引：just lan add C:/path/to/app-release.apk
add *apks:
	& "{{justfile_directory()}}/scripts/lan-repo.ps1" -Action add {{apks}}; if ($LASTEXITCODE) { exit $LASTEXITCODE }

# 整包下架并重建索引：just lan remove com.example.app
remove *pkgs:
	& "{{justfile_directory()}}/scripts/lan-repo.ps1" -Action remove {{pkgs}}; if ($LASTEXITCODE) { exit $LASTEXITCODE }

# 前台起局域网服务（Ctrl+C 停）
serve port=PORT:
	& "{{justfile_directory()}}/scripts/serve.ps1" -Action serve -Port {{port}}; if ($LASTEXITCODE) { exit $LASTEXITCODE }

# 托盘图标 + 局域网服务（常驻后台）；点托盘「打开管理界面」开原生窗口
tray port=PORT:
	& "{{justfile_directory()}}/scripts/lanrepo.ps1" tray --port {{port}}; if ($LASTEXITCODE) { exit $LASTEXITCODE }

# 原生管理界面（Slint 窗口，关掉就退出，不常驻）
win port=PORT:
	& "{{justfile_directory()}}/scripts/lanrepo.ps1" win --port {{port}}; if ($LASTEXITCODE) { exit $LASTEXITCODE }

# win 的别名（老脚本里的 just lan ui 继续可用）
ui port=PORT:
	& "{{justfile_directory()}}/scripts/lanrepo.ps1" win --port {{port}}; if ($LASTEXITCODE) { exit $LASTEXITCODE }

# 只起 HTTP 服务（前台，无界面）
serve-only port=PORT:
	& "{{justfile_directory()}}/scripts/lanrepo.ps1" serve --port {{port}}; if ($LASTEXITCODE) { exit $LASTEXITCODE }

# 看仓库状态（不依赖 PowerShell 脚本）
status-ui port=PORT:
	& "{{justfile_directory()}}/scripts/lanrepo.ps1" status --port {{port}}; if ($LASTEXITCODE) { exit $LASTEXITCODE }
