"""生成 Mira 的应用图标（assets/mira.ico + assets/mira.png）。

图形：深色圆角方块上的一只眼睛——白色实心杏仁 + 蓝色瞳孔（Mira = 凝视）。
每个尺寸单独绘制（8 倍超采样后缩放），16px 下只保留眼睛与蓝瞳两个层次。
运行：python tools/gen_icon.py
"""

from __future__ import annotations

from pathlib import Path

from PIL import Image, ImageDraw

BG = (0x1A, 0x1B, 0x1F)
BORDER = (0x3A, 0x3C, 0x42)
INK = (0xED, 0xF1, 0xF7)
ACCENT = (0x7C, 0xB2, 0xFF)

SS = 8  # 超采样倍数
SIZES = (16, 20, 24, 32, 40, 48, 64, 128, 256)

# 眼睛几何（相对画布 0..1）
EYE_W = 0.58
EYE_H = 0.33
HOLE_R = 0.118  # 瞳孔外的深色环
PUPIL_R = 0.088  # 蓝色瞳孔


def bezier(p0, p1, p2, p3, steps=240):
    points = []
    for i in range(steps + 1):
        t = i / steps
        u = 1 - t
        x = u**3 * p0[0] + 3 * u * u * t * p1[0] + 3 * u * t * t * p2[0] + t**3 * p3[0]
        y = u**3 * p0[1] + 3 * u * u * t * p1[1] + 3 * u * t * t * p2[1] + t**3 * p3[1]
        points.append((x, y))
    return points


def almond(size: int, width: float = EYE_W, height: float = EYE_H):
    """上下两条贝塞尔弧交于左右眼角，构成杏仁形。"""
    s = size
    cx = cy = 0.5 * s
    hw, hh = width * s / 2, height * s / 2
    left, right = (cx - hw, cy), (cx + hw, cy)
    top1, top2 = (cx - hw * 0.66, cy - hh), (cx + hw * 0.66, cy - hh)
    lo1, lo2 = (cx - hw * 0.66, cy + hh), (cx + hw * 0.66, cy + hh)
    return bezier(left, top1, top2, right) + bezier(right, lo2, lo1, left)


def draw_icon(size: int) -> Image.Image:
    s = size * SS
    img = Image.new("RGBA", (s, s), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)

    # 底：圆角方块（Windows 11 图标留一点边距）
    inset = 0.02 * s
    d.rounded_rectangle(
        (inset, inset, s - inset, s - inset),
        radius=0.235 * s,
        fill=BG,
        outline=BORDER,
        width=max(2, round(0.008 * s)),
    )

    # 眼睛几何（相对画布 0..1）
    if size <= 24:
        # 极小尺寸：省掉深色环，眼形画大一点，白眼球面积更大，蓝瞳直接落在白底上
        eye_w, eye_h, hole_r, pupil_r = 0.66, 0.40, 0.0, 0.110
    elif size < 48:
        eye_w, eye_h, hole_r, pupil_r = EYE_W, EYE_H, 0.112, 0.090
    else:
        eye_w, eye_h, hole_r, pupil_r = EYE_W, EYE_H, HOLE_R, PUPIL_R

    # 眼白
    d.polygon(almond(s, eye_w, eye_h), fill=INK + (255,))

    # 瞳孔：先挖深色环，再放蓝瞳
    if hole_r > 0:
        hole = hole_r * s
        d.ellipse(
            (0.5 * s - hole, 0.5 * s - hole, 0.5 * s + hole, 0.5 * s + hole), fill=BG + (255,)
        )
    pupil = pupil_r * s
    d.ellipse(
        (0.5 * s - pupil, 0.5 * s - pupil, 0.5 * s + pupil, 0.5 * s + pupil),
        fill=ACCENT + (255,),
    )

    # 小尺寸不做高光（会糊成一团）
    if size >= 48:
        hr = 0.022 * s
        hx, hy = 0.468 * s, 0.468 * s
        d.ellipse((hx - hr, hy - hr, hx + hr, hy + hr), fill=(255, 255, 255, 255))

    return img.resize((size, size), Image.LANCZOS)


def main() -> None:
    root = Path(__file__).resolve().parent.parent
    out = root / "assets"
    out.mkdir(exist_ok=True)

    frames = [draw_icon(size) for size in SIZES]
    biggest = frames[-1]
    biggest.save(out / "mira.png")
    frames[-1].save(
        out / "mira.ico",
        format="ICO",
        sizes=[(size, size) for size in SIZES],
        append_images=frames[:-1],
    )

    # 预览：大图 + 小尺寸实际大小与放大版
    sheet = Image.new("RGBA", (560, 300), (0x0E, 0x0E, 0x0E, 255))
    sheet.alpha_composite(biggest.resize((256, 256), Image.LANCZOS), (24, 22))
    x = 304
    for size in (48, 32, 24, 16):
        icon = draw_icon(size)
        sheet.alpha_composite(icon, (x, 22))
        zoom = 4
        sheet.alpha_composite(icon.resize((size * zoom, size * zoom), Image.NEAREST), (x, 90))
        x += size * zoom + 12
    sheet.save(out / "mira-preview.png")
    print(f"wrote {out/'mira.ico'} ({len(SIZES)} sizes), mira.png, mira-preview.png")


if __name__ == "__main__":
    main()
