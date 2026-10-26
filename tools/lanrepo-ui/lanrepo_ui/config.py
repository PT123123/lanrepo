"""仓库根的解析，和 lanpub 共用同一份用户级配置。

lanpub config <目录> 会把仓库根写进 %LOCALAPPDATA%\\lanrepo\\config.json，
这里读同一份，所以两个工具永远指向同一个仓库。
"""

from __future__ import annotations

import json
import os
from pathlib import Path

APP_NAME = "lanrepo"


def user_config_path() -> Path:
    if os.name == "nt":
        base = Path(os.environ.get("LOCALAPPDATA") or Path.home() / "AppData" / "Local")
    else:
        base = Path(os.environ.get("XDG_CONFIG_HOME") or str(Path.home() / ".config"))
    return base / APP_NAME / "config.json"


def read_user_config() -> dict:
    path = user_config_path()
    if not path.is_file():
        return {}
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return {}


def write_user_config(data: dict) -> Path:
    path = user_config_path()
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8")
    return path


# 设置项的默认值。写进 %LOCALAPPDATA%\lanrepo\config.json 的 "settings" 段。
DEFAULT_SETTINGS: dict[str, bool] = {
    # 开机自启：默认开启，登录后自动拉起托盘 + 仓库服务。
    "autostart": True,
}


def read_settings() -> dict:
    """读设置，缺省项用 DEFAULT_SETTINGS 兜底。"""
    stored = read_user_config().get("settings")
    values = dict(DEFAULT_SETTINGS)
    if isinstance(stored, dict):
        for key, default in DEFAULT_SETTINGS.items():
            value = stored.get(key, default)
            if isinstance(default, bool) and isinstance(value, bool):
                values[key] = value
    return values


def write_settings(values: dict) -> Path:
    """写设置，保留 config.json 里的其它键（比如 repo_root）。"""
    config = read_user_config()
    stored = config.get("settings")
    stored = dict(stored) if isinstance(stored, dict) else {}
    stored.update(values)
    config["settings"] = stored
    return write_user_config(config)


def _looks_like_repo(path: Path) -> bool:
    return (path / "scripts" / "lan-repo.ps1").is_file()


def resolve_repo_root(override: str | None = None) -> Path:
    """找出 lanrepo 仓库根目录。

    顺序：命令行 --repo > LANREPO_HOME > 用户级配置 > 从当前目录往上找。
    """
    candidates: list[Path] = []
    if override:
        candidates.append(Path(override).expanduser())
    env = os.environ.get("LANREPO_HOME")
    if env:
        candidates.append(Path(env).expanduser())
    recorded = read_user_config().get("repo_root")
    if recorded:
        candidates.append(Path(recorded).expanduser())

    here = Path.cwd().resolve()
    for parent in [here, *here.parents]:
        candidates.append(parent)
        candidates.append(parent / "lanrepo")

    for candidate in candidates:
        try:
            root = candidate.resolve()
        except OSError:
            continue
        if _looks_like_repo(root):
            return root

    raise SystemExit(
        "找不到 lanrepo 仓库根目录。\n"
        "  显式指定：lanrepo-ui --repo <lanrepo 目录> ...\n"
        "  或者记一次：lanpub config <lanrepo 目录>"
    )
