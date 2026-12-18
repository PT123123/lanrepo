# 局域网 F-Droid 仓库工具链。原生 Windows + uv 装的 fdroidserver，不用 WSL。
# 用法：
#   just lan init              一次性建仓库密钥 + config.yml + apksigner 垫片
#   just lan add <apk 路径...>  收包并重扫索引
#   just lan remove <包名...>   整包下架（所有版本 + 图标 + metadata）并重扫索引
#   just lan status            看索引内容 / 服务条件
# 三个 Windows 专属的坑（详见 README.md）都在这里处理：
#   1. fdroidserver 只认无扩展名的 apksigner，Windows 上叫 apksigner.bat -> 用 tools/apksigner-shim 生成的 exe
#   2. 中文 Windows 的 java 工具输出 GBK，fdroidserver 按 utf-8 解码会炸 -> 本命令内强制英文 locale
#   3. --nosign 仍要 repo_pubkey -> init 时用 keytool 导出的 der 十六进制写进 config.yml

[CmdletBinding()]
param(
    [Parameter(Position = 0)]
    [string]$Action = 'status',
    [Parameter(Position = 1, ValueFromRemainingArguments = $true)]
    [string[]]$Paths = @()
)

$ErrorActionPreference = 'Stop'
try { [Console]::OutputEncoding = [Text.Encoding]::UTF8 } catch {}

$Root      = Split-Path -Parent $PSScriptRoot
$RepoDir   = Join-Path $Root 'repo'
$KeyDir    = Join-Path $Root 'keys'
$ConfigFile = Join-Path $Root 'config.yml'
$KeyStore  = Join-Path $KeyDir 'lanrepo.p12'
$KeyPass   = Join-Path $KeyDir 'storepass.txt'
$ShimDir   = Join-Path $Root 'tools/apksigner-shim'

function Sdk-Path {
    if ($env:ANDROID_HOME -and (Test-Path $env:ANDROID_HOME)) { return $env:ANDROID_HOME }
    $candidate = Join-Path $env:LOCALAPPDATA 'Android\Sdk'
    if (Test-Path $candidate) { return $candidate }
    throw '找不到 Android SDK，请设 ANDROID_HOME'
}

function Workshop-Tool($Name) {
    # C:\workshop\<name>-<版本>\<name>.exe，取版本号最高的一份
    $best = $null; $bestKey = $null
    Get-ChildItem -LiteralPath 'C:\workshop' -Directory -Force -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -like "$Name-*" } |
        ForEach-Object {
            $exe = Join-Path $_.FullName "$Name.exe"
            if (Test-Path -LiteralPath $exe) {
                $key = if ($_.Name -match '-(\d+)\.(\d+)\.(\d+)$') {
                    [version]("$($Matches[1]).$($Matches[2]).$($Matches[3])")
                } else { [version]'0.0.0' }
                if (-not $bestKey -or $key -gt $bestKey) { $bestKey = $key; $best = $exe }
            }
        }
    return $best
}

function Tool-Path($Name) {
    $cmd = Get-Command $Name -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    if ($Name -eq 'lanrepo') {
        $ws = Workshop-Tool $Name
        if ($ws) { return $ws }
    }
    $local = Join-Path $env:USERPROFILE ".local\bin\$Name.exe"
    if (Test-Path $local) { return $local }
    return $null
}

function Require-Tool($Name, $Hint) {
    $p = Tool-Path $Name
    if (-not $p) { throw "找不到 $Name。$Hint" }
    return $p
}

function Get-Sha256($Path) {
    # Avoid Get-FileHash's Microsoft.PowerShell.Utility module auto-loading;
    # lanpub can be launched from hosts that override PSModulePath.
    $sha256 = [Security.Cryptography.SHA256]::Create()
    $stream = [IO.File]::OpenRead($Path)
    try {
        $bytes = $sha256.ComputeHash($stream)
        return ([BitConverter]::ToString($bytes) -replace '-', '').ToLowerInvariant()
    } finally {
        $stream.Dispose()
        $sha256.Dispose()
    }
}

# java 工具的输出语言只在这次调用里改，不落全局环境变量，别影响其它 Java 程序
function Enter-EnglishJava {
    $script:PrevJavaToolOptions = $env:JAVA_TOOL_OPTIONS
    $env:JAVA_TOOL_OPTIONS = '-Duser.language=en -Duser.country=US -Dfile.encoding=UTF-8'
}
function Leave-EnglishJava {
    $env:JAVA_TOOL_OPTIONS = $script:PrevJavaToolOptions
}

function Invoke-Native {
    param([string]$Exe, [string[]]$Arguments, [string]$WorkingDirectory)
    # 原生程序爱往 stderr 写信息行，PS5.1 在 Stop 下会把它洗成 NativeCommandError
    $prev = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    $lines = @()
    if ($WorkingDirectory) {
        Push-Location $WorkingDirectory
        try { $lines = & $Exe @Arguments 2>&1 } finally { Pop-Location }
    } else {
        $lines = & $Exe @Arguments 2>&1
    }
    $code = $LASTEXITCODE
    $ErrorActionPreference = $prev
    $clean = @($lines | ForEach-Object { "$_" } | Where-Object { $_ -notmatch '^Picked up JAVA_TOOL_OPTIONS' })
    return [pscustomobject]@{ ExitCode = $code; Lines = $clean }
}

function Do-Init {
    $sdk = Sdk-Path
    New-Item -ItemType Directory -Force -Path $RepoDir | Out-Null
    New-Item -ItemType Directory -Force -Path $KeyDir  | Out-Null

    $uv = Require-Tool 'uv' '本机需要 uv 来装 fdroidserver。'
    $fdroid = Tool-Path 'fdroid'
    if (-not $fdroid) {
        Write-Host '==> 安装 fdroidserver（uv tool）' -ForegroundColor Cyan
        Invoke-Native $uv @('tool', 'install', 'fdroidserver') $null | ForEach-Object { $_.Lines }
        $fdroid = Require-Tool 'fdroid' "装完仍找不到，手工跑：uv tool install fdroidserver"
    }
    Write-Host "==> fdroidserver : $fdroid"

    $apksigner = Tool-Path 'apksigner'
    if (-not $apksigner) {
        Write-Host '==> 安装 apksigner 垫片' -ForegroundColor Cyan
        Invoke-Native $uv @('tool', 'install', $ShimDir) $null | ForEach-Object { $_.Lines }
        $apksigner = Require-Tool 'apksigner' "装完仍找不到，检查 $ShimDir"
    }
    Write-Host "==> apksigner  : $apksigner"

    $keytool = Require-Tool 'keytool' '需要 JDK（本机 Microsoft JDK 里有 keytool）。'
    if (-not (Test-Path $KeyStore)) {
        if (-not (Test-Path $KeyPass)) {
            $chars = @(65..90) + @(97..122) + @(48..57)
            $pass = -join ($chars | Get-Random -Count 24 | ForEach-Object { [char]$_ })
            [IO.File]::WriteAllText($KeyPass, $pass, [Text.Encoding]::ASCII)
        }
        $pass = [IO.File]::ReadAllText($KeyPass).Trim()
        Write-Host '==> 生成仓库签名密钥（PKCS12；BKS 需要 BouncyCastle，本机没有）' -ForegroundColor Cyan
        Enter-EnglishJava
        try {
            $r = Invoke-Native $keytool @('-genkeypair', '-alias', 'repo', '-keyalg', 'RSA',
                '-keysize', '2048', '-validity', '10000', '-storetype', 'PKCS12',
                '-keystore', $KeyStore, '-storepass', $pass, '-dname', 'CN=obtainapk-lanrepo') $null
        } finally { Leave-EnglishJava }
        if ($r.ExitCode -ne 0) { throw ('keytool 建密钥失败：' + ($r.Lines -join ' ')) }
    }
    $pass = [IO.File]::ReadAllText($KeyPass).Trim()

    $der = Join-Path $KeyDir 'repo.der'
    Enter-EnglishJava
    try {
        $r = Invoke-Native $keytool @('-exportcert', '-alias', 'repo', '-storetype', 'PKCS12',
            '-keystore', $KeyStore, '-storepass', $pass, '-file', $der) $null
        if ($r.ExitCode -ne 0) { throw ('keytool 导出证书失败：' + ($r.Lines -join ' ')) }
    } finally { Leave-EnglishJava }
    $bytes = [IO.File]::ReadAllBytes($der)
    if ($bytes.Length -lt 20) { throw "导出的证书看着不对：$der 只有 $($bytes.Length) 字节" }
    $hex = -join ($bytes | ForEach-Object { $_.ToString('x2') })

    $lines = @(
        '# 由 just lan init 生成。Obtainium 不验仓库签名，repo_pubkey 只是 fdroidserver 建索引的必填项。',
        "sdk_path: `"$($sdk -replace '\\','/')`"",
        'keystore: NONE',
        "apksigner: `"$($apksigner -replace '\\','/')`"",
        "repo_pubkey: $hex"
    )
    [IO.File]::WriteAllLines($ConfigFile, $lines, (New-Object Text.UTF8Encoding $false))
    Write-Host "==> 已写 $ConfigFile" -ForegroundColor Green
    Write-Host '==> 下一步：just lan add <apk 路径>，再 just lan serve' -ForegroundColor Green
}

function Read-IndexV2 {
    $p = Join-Path $RepoDir 'index-v2.json'
    if (-not (Test-Path $p)) { return $null }
    return (ConvertFrom-Json ([IO.File]::ReadAllText($p, [Text.Encoding]::UTF8)))
}

function Show-Index {
    $index = Read-IndexV2
    if (-not $index) { Write-Host '索引还没生成（index-v2.json 不存在）' -ForegroundColor Yellow; return }
    $total = 0
    foreach ($pkg in $index.packages.PSObject.Properties) {
        $name = $pkg.Name
        $meta = $pkg.Value.metadata
        $display = ''
        if ($meta -and $meta.name) {
            if ($meta.name -is [string]) { $display = $meta.name }
            elseif ($meta.name.PSObject.Properties['en-US']) { $display = $meta.name.'en-US' }
        }
        $codes = @()
        foreach ($v in $pkg.Value.versions.PSObject.Properties) { $codes += [int]$v.Value.manifest.versionCode }
        [array]::Sort($codes)
        $latest = if ($codes.Count -gt 0) { $codes[$codes.Count - 1] } else { 0 }
        $total += $codes.Count
        Write-Host ("  {0}  vcode={1}  {2}  ({3} 个版本)" -f $name, $latest, $display, $codes.Count)
    }
    Write-Host ("索引里共 {0} 个包 / {1} 个构建" -f @($index.packages.PSObject.Properties).Count, $total) -ForegroundColor Cyan
}

function Test-IndexFiles {
    $index = Read-IndexV2
    if (-not $index) { return }
    $missing = @()
    foreach ($pkg in $index.packages.PSObject.Properties) {
        foreach ($v in $pkg.Value.versions.PSObject.Properties) {
            $rel = "$($v.Value.file.name)".TrimStart('/')
            if (-not (Test-Path (Join-Path $RepoDir $rel))) { $missing += $rel }
        }
    }
    if ($missing.Count -gt 0) {
        Write-Host "索引里点名但仓库里缺的文件：$($missing -join ', ')" -ForegroundColor Red
    } else {
        Write-Host '索引点名的文件全在仓库里' -ForegroundColor Green
    }
}

function Do-Add {
    if (-not (Test-Path $ConfigFile)) { throw '先跑 just lan init' }
    if ($Paths.Count -eq 0) { throw '用法：just lan add <apk 路径> [<apk 路径> ...]' }
    $fdroid = Require-Tool 'fdroid' '先跑 just lan init 让它装上。'
    $known = @{}
    $index = Read-IndexV2
    if ($index) {
        foreach ($pkg in $index.packages.PSObject.Properties) {
            foreach ($v in $pkg.Value.versions.PSObject.Properties) {
                $known["$($v.Value.file.sha256)".ToLower()] = "$($v.Value.file.name)".TrimStart('/')
            }
        }
    }
    $copied = @()
    foreach ($p in $Paths) {
        $full = (Resolve-Path $p).Path
        if ($full -notmatch '\.(apk|apk\.zst|apks|apkm)$') { throw "不像 Android 包：$full" }
        # 字节级重复必须先挡掉：fdroid 会把它改名成 <包名>_<vcode>_<hash>.apk 再报 duplicate 退出，
        # 留下那份改名文件让之后每次 update 都失败
        $hash = Get-Sha256 $full
        if ($known.ContainsKey($hash)) {
            Write-Host ("==> 跳过 {0}：仓库里已有同一份内容（{1}）" -f (Split-Path -Leaf $full), $known[$hash]) -ForegroundColor Yellow
            continue
        }
        Copy-Item -Force $full (Join-Path $RepoDir (Split-Path -Leaf $full))
        $copied += (Split-Path -Leaf $full)
    }
    if ($copied.Count -eq 0) {
        Write-Host '==> 没有新内容要入仓，索引保持不变' -ForegroundColor Green
        Show-Index
        Test-IndexFiles
        return
    }
    Write-Host "==> 入仓：$($copied -join ', ')" -ForegroundColor Cyan
    Enter-EnglishJava
    try {
        $r = Invoke-Native $fdroid @('update', '--create-metadata', '--rename-apks', '--nosign', '--pretty') $Root
        $r.Lines | Select-Object -Last 12
        if ($r.ExitCode -ne 0) { throw "fdroid update 返回 $($r.ExitCode)" }
    } finally { Leave-EnglishJava }
    Write-Host '==> 索引内容' -ForegroundColor Cyan
    Show-Index
    Test-IndexFiles
    $archived = Get-ChildItem (Join-Path $Root 'archive') -Filter '*.apk' -ErrorAction SilentlyContinue
    if ($archived) {
        Write-Host "注意：这些包被判定签名无效、已挪到 archive/：$(($archived | ForEach-Object { $_.Name }) -join ', ')" -ForegroundColor Yellow
    }
}

function Do-Remove {
    if (-not (Test-Path $ConfigFile)) { throw '先跑 just lan init' }
    if ($Paths.Count -eq 0) { throw '用法：just lan remove <包名> [<包名> ...]' }
    $fdroid = Require-Tool 'fdroid' '先跑 just lan init 让它装上。'

    $removed = @()
    foreach ($pkg in $Paths) {
        # 包名要当文件名通配符用，不合法的一律拒绝，防路径穿越
        if ($pkg -notmatch '^[A-Za-z][A-Za-z0-9_]*(\.[A-Za-z][A-Za-z0-9_]*)+$') {
            throw "不像 Java 包名，拒绝处理：$pkg"
        }
        $targets = @()
        $targets += @(Get-ChildItem $RepoDir -Filter "$pkg`_*.apk" -File -ErrorAction SilentlyContinue)
        $iconsDir = Join-Path $RepoDir 'icons'
        if (Test-Path $iconsDir) {
            # 图标名形如 <包名>.<versionCode>.png 或 <包名>.png；按正则精确匹配，
            # 不用通配符，避免误伤同前缀的其它包（如 com.a.b 与 com.a.b.c）
            $targets += @(Get-ChildItem $iconsDir -File -ErrorAction SilentlyContinue |
                Where-Object { $_.Name -match "^$([regex]::Escape($pkg))(\.\d+)?\.(png|jpg)$" })
        }
        $archiveDir = Join-Path $Root 'archive'
        if (Test-Path $archiveDir) {
            $targets += @(Get-ChildItem $archiveDir -Filter "$pkg`_*.apk" -File -ErrorAction SilentlyContinue)
        }
        $yml = Join-Path $Root "metadata/$pkg.yml"
        if (Test-Path $yml) { $targets += @(Get-Item $yml) }

        if ($targets.Count -eq 0) {
            Write-Host "==> 跳过 $pkg：仓库里没有它的任何文件" -ForegroundColor Yellow
            continue
        }
        foreach ($t in $targets) {
            Remove-Item -Force -LiteralPath $t.FullName
            Write-Host ("  删 " + $t.FullName.Substring($Root.Length + 1))
        }
        $removed += $pkg
    }

    if ($removed.Count -eq 0) {
        Write-Host '==> 没删任何东西，索引保持不变' -ForegroundColor Green
        Show-Index
        return
    }
    Write-Host "==> 已移除：$($removed -join ', ')，重建索引" -ForegroundColor Cyan
    Enter-EnglishJava
    try {
        $r = Invoke-Native $fdroid @('update', '--rename-apks', '--nosign', '--pretty') $Root
        $r.Lines | Select-Object -Last 12
        if ($r.ExitCode -ne 0) { throw "fdroid update 返回 $($r.ExitCode)" }
    } finally { Leave-EnglishJava }
    Write-Host '==> 索引内容' -ForegroundColor Cyan
    Show-Index
    Test-IndexFiles
}

function Do-Status {
    Write-Host "仓库目录 : $RepoDir"
    Write-Host "config   : $(if (Test-Path $ConfigFile) { '已生成' } else { '缺失，跑 just lan init' })"
    $indexXml = Join-Path $RepoDir 'index.xml'
    if (Test-Path $indexXml) {
        Write-Host "index.xml: $((Get-Item $indexXml).LastWriteTime)  ($([int]((Get-Item $indexXml).Length / 1024)) KB)"
    }
    Show-Index
    Test-IndexFiles
    $apks = @(Get-ChildItem $RepoDir -Filter '*.apk' -ErrorAction SilentlyContinue)
    Write-Host ("仓库里 {0} 个 APK，共 {1} MB" -f $apks.Count, [int](($apks | Measure-Object Length -Sum).Sum / 1MB)) -ForegroundColor Cyan
    $caddy = Get-Command caddy -ErrorAction SilentlyContinue
    if ($caddy) { Write-Host "caddy    : $($caddy.Source)" } else { Write-Host 'caddy    : 未安装，just lan serve 会给出安装命令' -ForegroundColor Yellow }
    $ips = Get-NetIPAddress -AddressFamily IPv4 -ErrorAction SilentlyContinue |
        Where-Object { $_.IPAddress -like '192.168.*' -or $_.IPAddress -like '10.*' }
    foreach ($ip in $ips) { Write-Host "本机地址 : $($ip.IPAddress) ($($ip.InterfaceAlias))" }
}

switch ($Action.ToLower()) {
    'init'   { Do-Init }
    'add'    { Do-Add }
    'remove' { Do-Remove }
    'status' { Do-Status }
    default  { throw "未知动作：$Action（可用 init / add / remove / status）" }
}
