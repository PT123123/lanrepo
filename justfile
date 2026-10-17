# 局域网 F-Droid 仓库的入口层。实现全在 scripts/*.ps1，这里只留一行调用。
# 从项目根走：just lan init / just lan add <apk> / just lan serve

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

# 前台起局域网服务（Ctrl+C 停）
serve port=PORT:
	& "{{justfile_directory()}}/scripts/serve.ps1" -Action serve -Port {{port}}; if ($LASTEXITCODE) { exit $LASTEXITCODE }
