# 解析要运行的 lanrepo.exe：优先 C:\workshop 下版本号最高的 lanrepo-<ver> 目录，
# 其次才是 PATH 里的 lanrepo、以及旧的 ~\.local\bin\lanrepo.exe（迁移前的位置）。
# 只输出一行绝对路径，找不到就报错退出 1。
$ErrorActionPreference = 'Stop'
$Workshop = 'C:\workshop'

function Get-VersionKey($name) {
    # lanrepo-0.3.4 -> [0,3,4]；非版本目录排到最前
    if ($name -match '^lanrepo-(\d+)\.(\d+)\.(\d+)') {
        return @([int]$Matches[1], [int]$Matches[2], [int]$Matches[3])
    }
    return @(-1, -1, -1)
}

$candidates = @()
if (Test-Path -LiteralPath $Workshop) {
    Get-ChildItem -LiteralPath $Workshop -Directory -Force -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -match '^lanrepo-' } |
        ForEach-Object {
            $exe = Join-Path $_.FullName 'lanrepo.exe'
            if (Test-Path -LiteralPath $exe) {
                $key = Get-VersionKey $_.Name
                $candidates += [pscustomobject]@{
                    Path  = $exe
                    Major = $key[0]; Minor = $key[1]; Patch = $key[2]
                }
            }
        }
}

if ($candidates.Count -gt 0) {
    $best = $candidates | Sort-Object Major, Minor, Patch -Descending | Select-Object -First 1
    Write-Output $best.Path
    exit 0
}

$cmd = Get-Command 'lanrepo' -ErrorAction SilentlyContinue
if ($cmd) { Write-Output $cmd.Source; exit 0 }

$legacy = Join-Path $env:USERPROFILE '.local\bin\lanrepo.exe'
if (Test-Path -LiteralPath $legacy) { Write-Output $legacy; exit 0 }

Write-Error '找不到 lanrepo.exe：C:\workshop 下没有 lanrepo-<版本> 目录，PATH 和 ~\.local\bin 里也没有。先跑 just install。'
exit 1