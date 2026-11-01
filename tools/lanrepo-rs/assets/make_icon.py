# 生成 lanrepo 的图标资源，全部取自安卓端 ObtainAPK 的应用图标
# （assets/source_icon.png，从 obtainium/assets/graphics/icon-512x512.png 复制），
# 电脑端和手机端视觉上对应同一款应用。
#
# 产物：
#   lanrepo.ico              exe 的图标资源（build.rs 经 winresource 嵌入）
#   tray_icon_running.rgba   托盘运行态（原图彩色，64x64 raw RGBA）
#   tray_icon_stopped.rgba   托盘停止态（灰阶，64x64 raw RGBA）
#
# raw RGBA 而不是 PNG 进托盘，是为了运行时不用带 PNG 解码依赖。
#
# 用法：uv run --with pillow python assets/make_icon.py

from pathlib import Path

from PIL import Image, ImageOps

HERE = Path(__file__).resolve().parent
SOURCE = HERE / "source_icon.png"
ICO_SIZES = [16, 20, 24, 32, 40, 48, 64, 128, 256]
TRAY_SIZE = 64


def build_ico(base: Image.Image) -> None:
    frames = [base.resize((s, s), Image.Resampling.LANCZOS) for s in ICO_SIZES]
    largest = frames[-1]
    largest.save(
        HERE / "lanrepo.ico",
        format="ICO",
        append_images=frames[:-1],
        sizes=[(s, s) for s in ICO_SIZES],
    )


def tray_bytes(base: Image.Image, grayscale: bool) -> bytes:
    im = base.resize((TRAY_SIZE, TRAY_SIZE), Image.Resampling.LANCZOS)
    if grayscale:
        im = im.convert("LA").convert("RGBA")
    return im.tobytes()


def main() -> None:
    base = Image.open(SOURCE).convert("RGBA")
    build_ico(base)
    (HERE / "tray_icon_running.rgba").write_bytes(tray_bytes(base, False))
    (HERE / "tray_icon_stopped.rgba").write_bytes(tray_bytes(base, True))
    # 管理界面顶栏 logo / favicon（web/logo.png，磁盘优先、编译期内置兜底）
    web = HERE.parent / "web"
    base.resize((128, 128), Image.Resampling.LANCZOS).save(web / "logo.png")
    print(f"wrote lanrepo.ico + tray rgba ({TRAY_SIZE}x{TRAY_SIZE}) + web/logo.png from {SOURCE.name}")


if __name__ == "__main__":
    main()
