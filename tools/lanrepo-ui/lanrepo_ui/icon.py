"""托盘图标素材。

没有外部图标文件，直接用 Pillow 画一个：紫色渐变圆角方块 + 白色下载箭头。
服务停的时候换灰色，这样一眼能看出服务在不在跑。
"""

from __future__ import annotations

from PIL import Image, ImageDraw

RUNNING_TOP = (99, 102, 241)     # indigo-500
RUNNING_BOTTOM = (139, 92, 246)   # violet-500
STOPPED_TOP = (120, 124, 132)
STOPPED_BOTTOM = (86, 90, 98)


def make_icon_image(size: int = 64, running: bool = True) -> Image.Image:
    scale = 4
    unit = size * scale
    canvas = Image.new("RGBA", (unit, unit), (0, 0, 0, 0))

    # 渐变底
    top = RUNNING_TOP if running else STOPPED_TOP
    bottom = RUNNING_BOTTOM if running else STOPPED_BOTTOM
    gradient = Image.new("RGB", (1, unit))
    for y in range(unit):
        t = y / max(1, unit - 1)
        gradient.putpixel((0, y), tuple(
            int(top[i] + (bottom[i] - top[i]) * t) for i in range(3)
        ))
    gradient = gradient.resize((unit, unit))

    mask = Image.new("L", (unit, unit), 0)
    ImageDraw.Draw(mask).rounded_rectangle(
        [0, 0, unit - 1, unit - 1], radius=int(unit * 0.22), fill=255
    )
    canvas.paste(gradient, (0, 0), mask)

    draw = ImageDraw.Draw(canvas)
    white = (255, 255, 255, 255)

    # 箭头：竖杆 + 三角头
    shaft_half = int(unit * 0.055)
    draw.rectangle(
        [unit // 2 - shaft_half, int(unit * 0.16), unit // 2 + shaft_half, int(unit * 0.52)],
        fill=white,
    )
    draw.polygon(
        [
            (int(unit * 0.34), int(unit * 0.47)),
            (int(unit * 0.66), int(unit * 0.47)),
            (unit // 2, int(unit * 0.69)),
        ],
        fill=white,
    )
    # 底下的托盘横线
    draw.rounded_rectangle(
        [int(unit * 0.26), int(unit * 0.75), int(unit * 0.74), int(unit * 0.81)],
        radius=int(unit * 0.03),
        fill=white,
    )

    return canvas.resize((size, size), Image.LANCZOS)
