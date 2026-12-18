# 局域网静态服务：把 repo/ 目录以 HTTP 开放给手机。
#   just lan serve              前台起服务（默认 8080）
#   just lan serve 8090         换端口
# 服务必须起在 Windows 侧；WSL2 是 NAT 模式，局域网其它设备进不来它的端口。

[CmdletBinding()]
param(
    [Parameter(Position = 0)]
    [string]$Action = 'serve',
    [Parameter(Position = 1)]
    [int]$Port = 8080
)

$ErrorActionPreference = 'Stop'
try { [Console]::OutputEncoding = [Text.Encoding]::UTF8 } catch {}

$Root    = Split-Path -Parent $PSScriptRoot
$RepoDir = Join-Path $Root 'repo'

function Get-LanIp {
    $ips = @(Get-NetIPAddress -AddressFamily IPv4 -ErrorAction SilentlyContinue |
        Where-Object {
            $_.IPAddress -notlike '127.*' -and
            ($_.IPAddress -like '192.168.*' -or $_.IPAddress -like '10.*' -or $_.IPAddress -like '172.*')
        })
    if ($ips.Count -eq 0) { return $null }

    # A PC may have more than one private IPv4 address (for example Ethernet,
    # Wi-Fi, Hyper-V, or a VPN). The phone normally shares the Wi-Fi LAN, so
    # prefer that interface for mDNS instead of whichever address Windows
    # happens to enumerate first.
    $wifiIps = @($ips | Where-Object { $_.InterfaceAlias -match '(?i)wlan|wi-?fi' })
    if ($wifiIps.Count -gt 0) { return $wifiIps[0].IPAddress }

    return $ips[0].IPAddress
}

function Require-Caddy {
    $cmd = Get-Command caddy -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    throw @"
没装 caddy。装一个（单文件，不用常驻 daemon，也不用配反向代理）：
    winget install --id CaddyServer.Caddy -e
装完重开一个终端再跑 just lan serve。
"@
}

function Do-Serve {
    # 优先用 lanrepo（Rust 单文件，仓库文件直出；管理界面是独立的原生窗口）。
    # 没装这个工具就退回 caddy 老路，保证手机端照样能下包。
    $ui = Get-Command lanrepo -ErrorAction SilentlyContinue
    if ($ui) {
        Write-Host '==> 用 lanrepo 起服务（手机端仓库；管理界面请在托盘里点「打开管理界面」）' -ForegroundColor Cyan
        & $ui.Source serve --port $Port
        if ($LASTEXITCODE) { exit $LASTEXITCODE }
        return
    }

    $exe = Require-Caddy
    if (-not (Test-Path (Join-Path $RepoDir 'index.xml'))) {
        Write-Warning 'repo/index.xml 还不存在，先跑 just lan init 再 just lan add <apk>'
    }
    $ip = Get-LanIp
    Write-Host "==> 根目录 $RepoDir" -ForegroundColor Cyan
    if ($ip) {
        Write-Host "==> 手机侧填这个当库地址：http://${ip}:$Port" -ForegroundColor Green
        Write-Host '    Obtainium 仓库索引：/index-v2.json、/index.xml（同时提供完整应用列表）'
    } else {
        Write-Host '==> 没识别到 192.168/10/172 地址，手机可能不在同一网段' -ForegroundColor Yellow
    }
    Write-Host '==> Ctrl+C 停' -ForegroundColor Cyan
    $mdnsScript = Join-Path $PSScriptRoot 'mdns-responder.ps1'
    $mdns = $null
    if ($ip) {
        $arguments = "-NoLogo -NoProfile -ExecutionPolicy Bypass -File `"$mdnsScript`" -Address $ip -Port $Port"
        $mdns = Start-Process -FilePath 'powershell.exe' -ArgumentList $arguments -WindowStyle Hidden -PassThru
        Start-Sleep -Milliseconds 300
        if ($mdns.HasExited) {
            Write-Warning 'mDNS 广播进程没有启动，手机仍可手动填写上面显示的地址。'
            $mdns = $null
        } else {
            Write-Host '==> 已通过 mDNS 发布 _obtainapk._tcp.local，手机会自动发现仓库'
        }
    }
    # file-server 自带 Range 支持和 .apk 的 Content-Type，几十 MB 的包能给下载进度
    try {
        & $exe file-server --root $RepoDir --listen ":$Port" --browse
        if ($LASTEXITCODE) { exit $LASTEXITCODE }
    } finally {
        if ($mdns -and -not $mdns.HasExited) { Stop-Process -Id $mdns.Id -Force }
    }
}

switch ($Action.ToLower()) {
    'serve'     { Do-Serve }
    default     { throw "未知动作：$Action（可用 serve）" }
}
