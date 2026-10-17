"""lanpub — 把本机构建的 APK 投进局域网 F-Droid 仓库。

命令装在 PATH 上，仓库位置从用户级配置解析，所以调用方（其它项目的构建脚本）
里不需要写任何本机绝对路径。
"""

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
from pathlib import Path

VERSION = "0.1.0"
NO_CONFIG = """还没告诉 lanpub 仓库在哪。跑一次：

    lanpub config <lanrepo 目录>

例如把仓库放在 ~/work/lanrepo，就填那个目录的路径（它里面有 scripts/lan-repo.ps1）。
也可以设环境变量 LANREPO_HOME 指向同一个目录。"""


def user_config_path() -> Path:
    if os.name == "nt":
        base = Path(os.environ.get("LOCALAPPDATA") or Path.home() / "AppData" / "Local")
        return base / "lanrepo" / "config.json"
    xdg = os.environ.get("XDG_CONFIG_HOME") or str(Path.home() / ".config")
    return Path(xdg) / "lanrepo" / "config.json"


def read_user_config() -> dict:
    path = user_config_path()
    if not path.is_file():
        return {}
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except (ValueError, OSError) as err:
        raise SystemExit(f"配置文件读不动：{path}\n{err}")


def resolve_repo_root(override: str | None) -> Path:
    if override:
        root = Path(override).expanduser()
    elif os.environ.get("LANREPO_HOME"):
        root = Path(os.environ["LANREPO_HOME"])
    else:
        recorded = read_user_config().get("repo_root")
        if not recorded:
            raise SystemExit(NO_CONFIG)
        root = Path(recorded)
    script = root / "scripts" / "lan-repo.ps1"
    if not script.is_file():
        raise SystemExit(
            f"{script} 不存在，仓库根指错了。\n重设：lanpub config <lanrepo 目录>"
        )
    return root


def run_ps1(root: Path, script_name: str, action: str, extra: list[str]) -> int:
    script = root / "scripts" / script_name
    shell = "powershell.exe" if os.name == "nt" else "pwsh"
    cmd = [shell, "-NoLogo", "-NoProfile", "-ExecutionPolicy", "Bypass",
           "-File", str(script), "-Action", action, *extra]
    sys.stdout.flush()  # 子进程直接写控制台，不刷的话本进程的输出会挤到后面
    return subprocess.call(cmd)


def find_aapt() -> Path | None:
    sdk = os.environ.get("ANDROID_HOME") or os.environ.get("ANDROID_SDK_ROOT")
    if not sdk:
        return None
    build_tools = Path(sdk) / "build-tools"
    if not build_tools.is_dir():
        return None
    for version in sorted((p for p in build_tools.iterdir() if p.is_dir()), reverse=True):
        exe = version / ("aapt.exe" if os.name == "nt" else "aapt")
        if exe.is_file():
            return exe
    return None


def inspect_apk(aapt: Path, apk: Path) -> dict | None:
    # aapt 只认本机形式的路径，POSIX 风格路径会让它静默输出空
    proc = subprocess.run([str(aapt), "dump", "badging", str(apk)],
                          capture_output=True, text=True, encoding="utf-8", errors="replace")
    text = proc.stdout
    head = re.search(r"^package: name='([^']+)' versionCode='(\d+)' versionName='([^']*)'",
                     text, re.M)
    if not head:
        return None
    label = re.search(r"^application-label:'([^']*)'", text, re.M)
    native = re.search(r"^native-code: (.*)$", text, re.M)
    return {
        "package": head.group(1),
        "version_code": int(head.group(2)),
        "version_name": head.group(3),
        "label": label.group(1) if label else "",
        "abis": re.findall(r"'([^']+)'", native.group(1)) if native else [],
    }


def index_versions(root: Path) -> dict[str, dict[int, set[str]]]:
    """仓库索引里现有的 (包名 -> {versionCode: {sha256}})。"""
    index_file = root / "repo" / "index-v2.json"
    if not index_file.is_file():
        return {}
    try:
        index = json.loads(index_file.read_text(encoding="utf-8"))
    except (ValueError, OSError):
        return {}
    known: dict[str, dict[int, set[str]]] = {}
    for package_id, package in (index.get("packages") or {}).items():
        by_code = known.setdefault(package_id, {})
        for version in (package.get("versions") or {}).values():
            code = int(version.get("manifest", {}).get("versionCode", 0))
            digest = str(version.get("file", {}).get("sha256", "")).lower()
            by_code.setdefault(code, set()).add(digest)
    return known


def sha256_of(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def preflight(root: Path, apks: list[Path], force: bool) -> list[str]:
    problems: list[str] = []
    aapt = find_aapt()
    if aapt is None:
        print("预检跳过：没找到 aapt（设 ANDROID_HOME 指向 SDK 就能开）")
        return problems
    known = index_versions(root)
    print("预检（APK 自带的包名/versionCode 对照仓库现有内容）：")
    for apk in apks:
        info = inspect_apk(aapt, apk)
        if info is None:
            problems.append(f"{apk.name}: aapt 读不出包信息")
            print(f"  {apk.name}  [坏] 读不出包信息")
            continue
        code = info["version_code"]
        existing = known.get(info["package"], {})
        current = max(existing, default=0)
        digest = sha256_of(apk)
        if not existing:
            verdict, note = "新包", "仓库里还没有这个包名"
        elif digest in existing.get(code, set()):
            verdict, note = "重复", f"仓库里已有字节相同的 {code}，入仓会被跳过"
        elif code == current:
            verdict, note = "撞车", f"仓库里的 {current} 是另一个内容，手机只会看到它"
            problems.append(f"{apk.name}: versionCode {code} 已被仓库里另一个内容占用")
        elif code < current:
            verdict, note = "落后", f"比仓库最新的 {current} 旧，手机不会切过来"
        else:
            verdict, note = "递增", f"仓库当前 {current}"
        if verdict == "递增" and len(info["abis"]) == 1:
            print(f"  {apk.name}  [提示] 只含 {info['abis'][0]} 一个 ABI，像是 per-ABI 分包；"
                  "同包名同 versionCode 的几份在仓库里会互相覆盖")
        print(f"  {info['package']}  vcode={code} ({info['version_name']})  {info['label']}"
              f"  [{note}]  -> {verdict}")
    if problems and not force:
        sys.stdout.flush()
        raise SystemExit("预检不通过（给这个项目 bump versionCode，或加 --force 强行入仓）：\n  "
                         + "\n  ".join(problems))
    return problems


def cmd_add(args) -> int:
    root = resolve_repo_root(args.repo)
    apks = [Path(p).expanduser().resolve() for p in args.apks]
    for apk in apks:
        if not apk.is_file():
            raise SystemExit(f"文件不存在：{apk}")
        if not re.search(r"\.(apk|apks|apkm|apk\.zst)$", apk.name, re.I):
            raise SystemExit(f"不像 Android 包：{apk}")
    preflight(root, apks, args.force)
    return run_ps1(root, "lan-repo.ps1", "add", [str(p) for p in apks])


def cmd_passthrough(args, script_name: str, action: str) -> int:
    root = resolve_repo_root(args.repo)
    return run_ps1(root, script_name, action, [])


def cmd_serve(args) -> int:
    root = resolve_repo_root(args.repo)
    extra = [str(args.port)] if args.port else []
    return run_ps1(root, "serve.ps1", "serve", extra)


def cmd_config(args) -> int:
    path = user_config_path()
    if args.path is None:
        recorded = read_user_config().get("repo_root")
        if recorded:
            print(f"仓库根 : {recorded}")
            print(f"配置文件: {path}")
        else:
            print(NO_CONFIG)
        return 0
    root = Path(args.path).expanduser().resolve()
    if not (root / "scripts" / "lan-repo.ps1").is_file():
        raise SystemExit(f"{root} 里没有 scripts/lan-repo.ps1，不像 lanrepo 目录")
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps({"repo_root": str(root)}, indent=2) + "\n", encoding="utf-8")
    print(f"仓库根已记下：{root}\n配置文件：{path}")
    return 0


def main(argv: list[str] | None = None) -> int:
    try:
        sys.stdout.reconfigure(errors="replace")
    except (AttributeError, ValueError):
        pass

    parser = argparse.ArgumentParser(
        prog="lanpub",
        description="把本机构建的 APK 发布到局域网 F-Droid 仓库",
    )
    parser.add_argument("--version", action="version", version=f"lanpub {VERSION}")
    parser.add_argument("--repo", help="临时指定仓库根，覆盖配置里的记录")
    sub = parser.add_subparsers(dest="command", required=True)

    p_add = sub.add_parser("add", help="收包并重扫索引：lanpub add <apk 路径...>")
    p_add.add_argument("apks", nargs="+")
    p_add.add_argument("--force", action="store_true", help="预检不过也强行入仓")
    p_add.set_defaults(func=cmd_add)

    sub.add_parser("init", help="一次性建密钥和 config.yml").set_defaults(
        func=lambda a: cmd_passthrough(a, "lan-repo.ps1", "init"))
    sub.add_parser("status", help="看索引内容和仓库状态").set_defaults(
        func=lambda a: cmd_passthrough(a, "lan-repo.ps1", "status"))
    p_serve = sub.add_parser("serve", help="前台起局域网静态服务")
    p_serve.add_argument("port", nargs="?", type=int, default=None)
    p_serve.set_defaults(func=cmd_serve)

    p_config = sub.add_parser("config", help="显示或设置仓库根（不带参数=显示）")
    p_config.add_argument("path", nargs="?")
    p_config.set_defaults(func=cmd_config)

    args = parser.parse_args(argv)
    return args.func(args)


if __name__ == "__main__":
    sys.exit(main())
