# 构建 lanrepo 并铺到 C:\workshop\lanrepo-<版本>\lanrepo.exe
# （与本机其它应用一致：版本化目录 + exe 内嵌版本号 == 目录名）。
# 同时把该目录维护进用户 PATH，让终端里 `lanrepo status` 之类的命令继续可用：
# 会先清掉旧的 C:\workshop\lanrepo-* 条目，再追加当前这份。
#
# 用法：just install
#       powershell -File scripts\install-lanrepo.ps1 -SkipBuild
param(
    [switch]$SkipBuild
)
$ErrorActionPreference = 'Stop'
try { [Console]::OutputEncoding = [Text.Encoding]::UTF8 } catch {}

$Root      = Split-Path -Parent $PSScriptRoot
$Manifest  = Join-Path $Root 'tools\lanrepo-rs\Cargo.toml'
$Workshop  = 'C:\workshop'
$ExeName   = 'lanrepo.exe'

function Read-Version($manifest) {
    $line = Select-String -LiteralPath $manifest -Pattern '^\s*version\s*=\s*"([^"]+)"' | Select-Object -First 1
    if (-not $line) { throw "读不到版本号：$manifest" }
    return $line.Matches[0].Groups[1].Value
}

$version = Read-Version $Manifest
$destDir = Join-Path $Workshop "lanrepo-$version"
$destExe = Join-Path $destDir $ExeName

if (-not $SkipBuild) {
    Write-Output "[build] cargo build --release（$version）"
    Push-Location (Join-Path $Root 'tools\lanrepo-rs')
    try {
        & cargo build --release
        if ($LASTEXITCODE -ne 0) { throw "cargo build 失败（exit=$LASTEXITCODE）" }
    } finally { Pop-Location }
}

$built = Join-Path $Root 'tools\lanrepo-rs\target\release\lanrepo.exe'
if (-not (Test-Path -LiteralPath $built)) { throw "没有构建产物：$built" }

New-Item -ItemType Directory -Force -Path $destDir | Out-Null
Copy-Item -LiteralPath $built -Destination $destExe -Force
Write-Output "[install] $destExe"

# --- 维护用户 PATH ---
$userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
if ($null -eq $userPath) { $userPath = '' }
$entries = $userPath -split ';' | Where-Object { $_ -ne '' }
$kept = $entries | Where-Object { $_ -notmatch '(?i)^C:\\workshop\\lanrepo(-[0-9.]+)?\\?$' -and $_ -ne $destDir }
$newPath = (@($kept) + $destDir) -join ';'
if ($newPath -ne $userPath) {
    [Environment]::SetEnvironmentVariable('Path', $newPath, 'User')
    Write-Output "[path] 已把 $destDir 写进用户 PATH"
}
# 当前会话立刻生效，方便紧接着跑 lanrepo
$env:Path = ($env:Path -split ';' | Where-Object { $_ -notmatch '(?i)^C:\\workshop\\lanrepo-[0-9.]+\\?$' }) -join ';'
if (($env:Path -split ';') -notcontains $destDir) { $env:Path = "$env:Path;$destDir" }

# 旧的 ~\.local\bin\lanrepo.exe 会让 PATH 解析到旧版本，提示一下
$legacy = Join-Path $env:USERPROFILE '.local\bin\lanrepo.exe'
if (Test-Path -LiteralPath $legacy) {
    Write-Output "[warn] 还有旧文件 $legacy，建议删掉（否则个别终端里可能解析到旧版本）"
}

$info = (Get-Item -LiteralPath $destExe).VersionInfo
Write-Output "[check] ProductVersion=$($info.ProductVersion)  目录名=lanrepo-$version"