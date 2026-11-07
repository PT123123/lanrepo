# 局域网 F-Droid 仓库的入口层。实现全在 scripts/*.ps1，这里只留一行调用。
# 从项目根走：just lan init / just lan add <apk> / just lan serve / just lan tray

set shell := ["powershell.exe", "-NoProfile", "-Command"]

PORT := "8080"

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

# 浏览器管理界面 + Windows 托盘图标（常驻后台）
tray port=PORT:
	lanrepo tray --port {{port}}; if ($LASTEXITCODE) { exit $LASTEXITCODE }

# 只开界面不起托盘（前台）
ui port=PORT:
	lanrepo serve --port {{port}}; if ($LASTEXITCODE) { exit $LASTEXITCODE }

# 看仓库状态（不依赖 PowerShell 脚本）
status-ui port=PORT:
	lanrepo status --port {{port}}; if ($LASTEXITCODE) { exit $LASTEXITCODE }
