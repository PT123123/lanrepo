# 把 lanrepo 子命令转发给 C:\workshop 里版本号最高的那份 exe。
# 只是为了在仓库里 `just tray/ui/status-ui` 不必依赖 PATH 里有 lanrepo。
param(
    [Parameter(ValueFromRemainingArguments = $true)]
    [string[]]$Rest
)

$ErrorActionPreference = 'Stop'
$exe = & (Join-Path $PSScriptRoot 'lanrepo-exe.ps1')
if (-not $exe) { exit 1 }

& $exe @Rest
exit $LASTEXITCODE