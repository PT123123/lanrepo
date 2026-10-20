"""读仓库索引（index-v2.json），转成界面好用的结构。

索引是 fdroidserver 生成的，字段名照抄 F-Droid v2 schema；这里只做归一化，
不改语义 —— 手机端读的是同一份文件，两边看到的必须一致。
"""

from __future__ import annotations

import json
from dataclasses import dataclass, field
from datetime import datetime, timezone
from pathlib import Path


def _localized(value, default: str = "") -> str:
    """F-Droid 的多语言字段：可能是字符串，也可能是 {locale: str}。"""
    if isinstance(value, str):
        return value
    if isinstance(value, dict):
        for key in ("zh-CN", "zh", "en-US"):
            hit = value.get(key)
            if isinstance(hit, str):
                return hit
        for hit in value.values():
            if isinstance(hit, str):
                return hit
    return default


@dataclass
class Version:
    version_code: int
    version_name: str
    size: int
    file: str
    sha256: str
    added: int
    nativecode: list[str] = field(default_factory=list)

    def to_dict(self) -> dict:
        return {
            "versionCode": self.version_code,
            "versionName": self.version_name,
            "size": self.size,
            "file": self.file,
            "sha256": self.sha256,
            "added": self.added,
            "nativecode": self.nativecode,
        }


@dataclass
class Package:
    id: str
    name: str
    icon: str | None
    categories: list[str]
    versions: list[Version]
    added: int
    last_updated: int

    @property
    def latest(self) -> Version | None:
        return self.versions[0] if self.versions else None

    def to_dict(self) -> dict:
        latest = self.latest
        return {
            "id": self.id,
            "name": self.name,
            "icon": self.icon,
            "categories": self.categories,
            "added": self.added,
            "lastUpdated": self.last_updated,
            "versionCount": len(self.versions),
            "totalSize": sum(v.size for v in self.versions),
            "latest": latest.to_dict() if latest else None,
            "versions": [v.to_dict() for v in self.versions],
        }


def _icon_name(metadata: dict) -> str | None:
    icon = metadata.get("icon")
    if isinstance(icon, str):
        return icon
    if isinstance(icon, dict):
        hit = icon.get("en-US")
        if not isinstance(hit, dict):
            hit = next((v for v in icon.values() if isinstance(v, dict)), None)
        if isinstance(hit, dict):
            name = hit.get("name")
            if isinstance(name, str):
                return name
    return None


def load_packages(root: Path) -> list[Package]:
    """读 index-v2.json。索引不存在就返回空列表（不是错误，仓库可能还没建）。"""
    index_file = root / "repo" / "index-v2.json"
    if not index_file.is_file():
        return []
    try:
        data = json.loads(index_file.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return []

    packages: list[Package] = []
    for package_id, package in (data.get("packages") or {}).items():
        metadata = package.get("metadata") or {}
        versions: list[Version] = []
        for raw in (package.get("versions") or {}).values():
            manifest = raw.get("manifest") or {}
            file_info = raw.get("file") or {}
            try:
                code = int(manifest.get("versionCode", 0))
            except (TypeError, ValueError):
                code = 0
            versions.append(
                Version(
                    version_code=code,
                    version_name=str(manifest.get("versionName", "")),
                    size=int(file_info.get("size") or 0),
                    file=str(file_info.get("name") or ""),
                    sha256=str(file_info.get("sha256") or ""),
                    added=int(raw.get("added") or metadata.get("added") or 0),
                    nativecode=[str(c) for c in (manifest.get("nativecode") or [])],
                )
            )
        versions.sort(key=lambda v: v.version_code, reverse=True)

        categories = metadata.get("categories")
        if isinstance(categories, str):
            categories = [categories]
        packages.append(
            Package(
                id=package_id,
                name=_localized(metadata.get("name"), package_id),
                icon=_icon_name(metadata),
                categories=[str(c) for c in (categories or [])],
                versions=versions,
                added=int(metadata.get("added") or 0),
                last_updated=int(metadata.get("lastUpdated") or 0),
            )
        )
    packages.sort(key=lambda p: p.name.lower())
    return packages


def repo_stats(root: Path) -> dict:
    """仓库目录的粗略统计：APK 数量、体积、索引更新时间。"""
    repo_dir = root / "repo"
    apk_count = 0
    total_bytes = 0
    if repo_dir.is_dir():
        for entry in repo_dir.iterdir():
            if entry.is_file() and entry.suffix.lower() == ".apk":
                apk_count += 1
                total_bytes += entry.stat().st_size

    index_file = repo_dir / "index-v2.json"
    index_updated = None
    if index_file.is_file():
        stamp = datetime.fromtimestamp(index_file.stat().st_mtime, timezone.utc)
        index_updated = stamp.astimezone().isoformat(timespec="seconds")

    return {
        "repoDir": str(repo_dir),
        "apkCount": apk_count,
        "totalBytes": total_bytes,
        "indexUpdated": index_updated,
    }
