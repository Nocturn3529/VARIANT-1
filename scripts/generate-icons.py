#!/usr/bin/env python3
"""Deterministically generate VARIANT-1 desktop packaging & branding assets.

Usage (from repo root):
    backend\\.venv\\Scripts\\python.exe scripts/generate-icons.py
    backend\\.venv\\Scripts\\python.exe scripts/generate-icons.py --flavor canary
    backend\\.venv\\Scripts\\python.exe scripts/generate-icons.py --flavor dev
    backend\\.venv\\Scripts\\python.exe scripts/generate-icons.py --check

Source of truth:
    Canonical VARIANT-1 V-1 monogram geometry (assets/branding/logo-monogram-dark.svg).
    Also refreshes assets/tray/* raster sizes so taskbar, window and tray match.

Generated outputs in assets/branding/:
    icon.ico                           Windows multi-size ICO (16,24,32,48,64,128,256)
    icon.icns                          macOS HIG 824/1024 padded ICNS
    VARIANT-1.icon/icon.json           macOS 26 Liquid Glass Icon Composer manifest
    VARIANT-1.icon/Assets/mark.png     1024x1024 foreground mark layer
    VARIANT-1.icon/Assets/mono.png     1024x1024 Clear/Tinted monochrome glass layer
    dmg-background.tiff                HiDPI 1x (600x380 @ 72dpi) + 2x (1200x760 @ 144dpi)
    dmg-volume.icns                    macOS DMG mounted volume icon
    nsis-sidebar.bmp                   164x314 24-bit dark monochrome NSIS wizard sidebar
    nsis-header.bmp                    150x57  24-bit dark monochrome NSIS header bitmap
"""

from __future__ import annotations

import argparse
import io
import json
import sys
from pathlib import Path
from PIL import Image, ImageChops, ImageDraw, ImageFont, TiffImagePlugin

ROOT = Path(__file__).resolve().parent.parent
TRAY_DIR = ROOT / "assets" / "tray"
SOURCE_ICON = TRAY_DIR / "icon_1024.png"
BRANDING_DIR = ROOT / "assets" / "branding"
FONT_MONO = ROOT / "frontend" / "main-deck" / "src" / "assets" / "fonts" / "geist-mono-latin.woff2"
FONT_SANS = ROOT / "frontend" / "main-deck" / "src" / "assets" / "fonts" / "geist-latin.woff2"

DARK_BASE_RGB = (9, 10, 10)  # #090a0a
DARK_BASE_HEX = "#090a0a"
BRAND_ACCENT_RGB = (163, 230, 53)  # #A3E635
V1_POLY_V = [(44, 230), (162, 230), (278, 595), (394, 230), (512, 230), (338, 770), (218, 770)]
V1_RECT_DASH = (498, 458, 498 + 182, 458 + 92)
V1_POLY_ONE = [
    (716, 296), (802, 230), (894, 230), (894, 670), (956, 670),
    (956, 770), (716, 770), (716, 670), (782, 670), (782, 356), (716, 408),
]
ICO_SIZES = [16, 24, 32, 48, 64, 128, 256]
ICNS_SIZES = [16, 32, 64, 128, 256, 512, 1024]
MAC_CANVAS = 1024
MAC_HIG_TILE = 824
MAC_HIG_RADIUS = 185

FLAVORS: dict[str, dict[str, object]] = {
    "release": {
        "label": "",
        "base_hex": "#090a0a",
        "base_rgb": (9, 10, 10),
        "accent_rgb": BRAND_ACCENT_RGB,
        "badge_bg": None,
        "badge_fg": (9, 10, 10),
    },
    "canary": {
        "label": "CANARY",
        "base_hex": "#120f08",
        "base_rgb": (18, 15, 8),
        "accent_rgb": (245, 158, 11),
        "badge_bg": (245, 158, 11, 242),
        "badge_fg": (9, 10, 10, 255),
    },
    "dev": {
        "label": "DEV",
        "base_hex": "#081014",
        "base_rgb": (8, 16, 20),
        "accent_rgb": (56, 189, 248),
        "badge_bg": (56, 189, 248, 242),
        "badge_fg": (9, 10, 10, 255),
    },
}


def load_font(path: Path, size: int) -> ImageFont.FreeTypeFont | ImageFont.ImageFont:
    try:
        return ImageFont.truetype(str(path), size)
    except Exception:
        return ImageFont.load_default()


def icon_color_literal(hex_color: str) -> str:
    value = hex_color.lstrip("#")
    r, g, b = (int(value[i : i + 2], 16) / 255.0 for i in (0, 2, 4))
    return f"srgb:{r:.5f},{g:.5f},{b:.5f},1.00000"


def render_v1_monogram(
    size: int = 1024,
    *,
    bg_rgba: tuple[int, int, int, int] = (0, 0, 0, 255),
    fg_rgba: tuple[int, int, int, int] = (255, 255, 255, 255),
    accent_rgba: tuple[int, int, int, int] = (163, 230, 53, 255),
    inset_scale: float = 0.84,
) -> Image.Image:
    """Super-sampled vector rasterization of the canonical V-1 monogram."""
    ss = 4 if size <= 512 else 2
    s = size * ss
    img = Image.new("RGBA", (s, s), bg_rgba)
    draw = ImageDraw.Draw(img)
    pad = (1.0 - inset_scale) * 0.5

    def map_pt(x: float, y: float) -> tuple[float, float]:
        return ((pad + (x / 1000.0) * inset_scale) * s, (pad + (y / 1000.0) * inset_scale) * s)

    draw.polygon([map_pt(x, y) for x, y in V1_POLY_V], fill=fg_rgba)
    x0, y0 = map_pt(V1_RECT_DASH[0], V1_RECT_DASH[1])
    x1, y1 = map_pt(V1_RECT_DASH[2], V1_RECT_DASH[3])
    draw.rectangle((x0, y0, x1, y1), fill=accent_rgba)
    draw.polygon([map_pt(x, y) for x, y in V1_POLY_ONE], fill=fg_rgba)
    return img.resize((size, size), Image.LANCZOS)


def load_source_art(source_path: Path = SOURCE_ICON, flavor: str = "release") -> Image.Image:
    del source_path
    base_rgb = tuple(FLAVORS[flavor]["base_rgb"])
    accent_rgb = tuple(FLAVORS[flavor]["accent_rgb"])
    return render_v1_monogram(
        1024,
        bg_rgba=base_rgb + (255,),
        fg_rgba=(255, 255, 255, 255),
        accent_rgba=accent_rgb + (255,),
        inset_scale=0.84,
    )


def rounded_mask(size: int, radius: int) -> Image.Image:
    """Super-sampled anti-aliased rounded-rectangle alpha mask."""
    scale = 2
    hi = Image.new("L", (size * scale, size * scale), 0)
    draw = ImageDraw.Draw(hi)
    draw.rounded_rectangle(
        (0, 0, size * scale - 1, size * scale - 1),
        radius=radius * scale,
        fill=255,
    )
    return hi.resize((size, size), Image.LANCZOS)


def apply_flavor_badge(img: Image.Image, flavor: str) -> Image.Image:
    """Overlay a subtle bottom-right pill badge when flavor is canary or dev."""
    spec = FLAVORS[flavor]
    label = str(spec["label"] or "")
    if not label:
        return img
    out = img.copy()
    w, h = out.size
    if w < 48:
        return out

    badge_bg = spec["badge_bg"]
    badge_fg = spec["badge_fg"]
    overlay = Image.new("RGBA", (w, h), (0, 0, 0, 0))
    draw = ImageDraw.Draw(overlay)

    pill_h = max(14, round(h * 0.145))
    pill_w = max(28, round(w * (0.44 if len(label) <= 3 else 0.62)))
    margin = max(4, round(w * 0.06))
    x1 = w - margin
    x0 = x1 - pill_w
    y1 = h - margin
    y0 = y1 - pill_h
    radius = pill_h // 2

    draw.rounded_rectangle(
        (x0, y0, x1, y1),
        radius=radius,
        fill=badge_bg,
        outline=(9, 10, 10, 230),
        width=max(1, round(w * 0.015)),
    )
    font_px = max(8, round(pill_h * 0.58))
    font = load_font(FONT_MONO, font_px)
    bbox = draw.textbbox((0, 0), label, font=font)
    tw, th = bbox[2] - bbox[0], bbox[3] - bbox[1]
    tx = x0 + (pill_w - tw) / 2 - bbox[0]
    ty = y0 + (pill_h - th) / 2 - bbox[1]
    draw.text((tx, ty), label, font=font, fill=badge_fg)
    return Image.alpha_composite(out, overlay)


def build_tight_tile(src: Image.Image, size: int = 1024, flavor: str = "release") -> Image.Image:
    """Crop the source artwork to its non-transparent bounds for Windows ICO frames."""
    bbox = src.getchannel("A").getbbox() or (0, 0, src.width, src.height)
    cropped = src.crop(bbox).resize((size, size), Image.LANCZOS)
    return apply_flavor_badge(cropped, flavor)


def build_mac_hig_icon(src: Image.Image, flavor: str = "release") -> Image.Image:
    """Place the icon tile on Apple's 824x824 HIG grid inside a 1024x1024 canvas."""
    bbox = src.getchannel("A").getbbox() or (0, 0, src.width, src.height)
    tile = src.crop(bbox).resize((MAC_HIG_TILE, MAC_HIG_TILE), Image.LANCZOS)
    mask = rounded_mask(MAC_HIG_TILE, MAC_HIG_RADIUS)
    tile_alpha = ImageChops.multiply(tile.getchannel("A"), mask)
    tile.putalpha(tile_alpha)
    tile = apply_flavor_badge(tile, flavor)

    canvas = Image.new("RGBA", (MAC_CANVAS, MAC_CANVAS), (0, 0, 0, 0))
    margin = (MAC_CANVAS - MAC_HIG_TILE) // 2
    canvas.alpha_composite(tile, (margin, margin))
    return canvas


def extract_foreground_layers(src: Image.Image, flavor: str = "release") -> tuple[Image.Image, Image.Image]:
    """Build crisp vector foreground mark and monochrome glass layer for VARIANT-1.icon."""
    del src
    accent_rgb = tuple(FLAVORS[flavor]["accent_rgb"])
    mark = render_v1_monogram(
        1024,
        bg_rgba=(0, 0, 0, 0),
        fg_rgba=(255, 255, 255, 255),
        accent_rgba=accent_rgb + (255,),
        inset_scale=0.78,
    )
    mark = apply_flavor_badge(mark, flavor)
    mono = render_v1_monogram(
        1024,
        bg_rgba=(0, 0, 0, 0),
        fg_rgba=(255, 255, 255, 255),
        accent_rgba=(220, 220, 220, 204),
        inset_scale=0.78,
    )
    return mark, mono


def build_icon_composer_manifest(flavor: str = "release") -> str:
    base_hex = str(FLAVORS[flavor]["base_hex"])
    color = icon_color_literal(base_hex)
    manifest = {
        "fill-specializations": [
            {"value": {"solid": color}},
            {"appearance": "dark", "value": {"solid": color}},
        ],
        "groups": [
            {
                "lighting": "individual",
                "specular": False,
                "translucency": {"enabled": False, "value": 0},
                "shadow": {"kind": "none", "opacity": 0},
                "blur-material": None,
                "layers": [
                    {
                        "name": "mark",
                        "image-name": "mark.png",
                        "glass": False,
                        "hidden-specializations": [
                            {"value": False},
                            {"appearance": "tinted", "value": True},
                        ],
                    },
                    {
                        "name": "mono",
                        "image-name": "mono.png",
                        "glass": True,
                        "hidden-specializations": [
                            {"value": True},
                            {"appearance": "tinted", "value": False},
                        ],
                    },
                ],
            }
        ],
        "supported-platforms": {"squares": "shared"},
    }
    return json.dumps(manifest, indent=2) + "\n"


def save_quantized_png(img: Image.Image, path: Path) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    buf = io.BytesIO()
    rgba = img.convert("RGBA")
    quantized = rgba.quantize(colors=256, method=Image.FASTOCTREE, dither=Image.NONE)
    if quantized.convert("RGBA").tobytes() == rgba.tobytes():
        quantized.save(buf, format="PNG", optimize=True)
    else:
        rgba.save(buf, format="PNG", optimize=True)
    path.write_bytes(buf.getvalue())


def save_ico(master: Image.Image, path: Path, sizes: list[int] = ICO_SIZES) -> None:
    """Write a deterministic multi-size Windows ICO containing every requested frame."""
    path.parent.mkdir(parents=True, exist_ok=True)
    top = master.resize((max(sizes), max(sizes)), Image.LANCZOS)
    buf = io.BytesIO()
    top.save(buf, format="ICO", sizes=[(s, s) for s in sizes])
    path.write_bytes(buf.getvalue())


def save_icns(master_1024: Image.Image, path: Path) -> None:
    """Write a multi-resolution macOS ICNS container (16..1024)."""
    path.parent.mkdir(parents=True, exist_ok=True)
    frames = [master_1024.resize((s, s), Image.LANCZOS) for s in ICNS_SIZES]
    buf = io.BytesIO()
    frames[0].save(buf, format="ICNS", append_images=frames[1:])
    path.write_bytes(buf.getvalue())


def build_dmg_volume_icon(src: Image.Image, flavor: str = "release") -> Image.Image:
    """1024x1024 dark monochrome DMG volume icon with the VARIANT-1 mark."""
    canvas = Image.new("RGBA", (1024, 1024), (0, 0, 0, 0))
    draw = ImageDraw.Draw(canvas)

    # Outer drive platter on the macOS HIG grid.
    draw.rounded_rectangle(
        (100, 128, 924, 916),
        radius=170,
        fill=(14, 15, 16, 255),
        outline=(44, 46, 50, 255),
        width=6,
    )
    # Recessed inner bay.
    draw.rounded_rectangle(
        (132, 156, 892, 842),
        radius=142,
        fill=(9, 10, 10, 255),
        outline=(28, 30, 33, 255),
        width=3,
    )
    # Front status slot + activity indicator LED.
    draw.rounded_rectangle(
        (372, 868, 652, 884),
        radius=8,
        fill=(24, 26, 28, 255),
    )
    accent = tuple(FLAVORS[flavor]["accent_rgb"]) + (235,)
    draw.ellipse((798, 864, 822, 888), fill=accent)

    # Embossed VARIANT-1 mark centered on the volume face.
    mark, _ = extract_foreground_layers(src, flavor="release")
    badge = mark.resize((520, 520), Image.LANCZOS)
    canvas.alpha_composite(badge, ((1024 - 520) // 2, 236))
    return apply_flavor_badge(canvas, flavor)


def render_dmg_background_frame(scale: int, flavor: str = "release") -> Image.Image:
    """Render a 600x380 (scale=1) or 1200x760 (scale=2) dark #090a0a DMG background.

    Rendered at 2x internal supersampling and downsampled with LANCZOS so vector
    lines, arrows, and typography are crisp at both 1x and 2x DPI.
    """
    ss = scale * 2
    w, h = 600 * ss, 380 * ss
    base_rgb = tuple(FLAVORS[flavor]["base_rgb"])
    img = Image.new("RGB", (w, h), base_rgb)
    draw = ImageDraw.Draw(img)

    # Subtle inset structural frame.
    inset = 18 * ss
    draw.rounded_rectangle(
        (inset, inset, w - inset - 1, h - inset - 1),
        radius=12 * ss,
        outline=(24, 26, 28),
        width=max(1, ss),
    )

    # Subtle icon drop-zone rings aligned with build.dmg.contents (170,190) and (430,190).
    for cx in (170 * ss, 430 * ss):
        cy = 186 * ss
        r = 56 * ss
        draw.rounded_rectangle(
            (cx - r, cy - r, cx + r, cy + r),
            radius=16 * ss,
            outline=(22, 24, 26),
            width=max(1, ss),
        )

    # Top VARIANT-1 wordmark typography.
    title_font = load_font(FONT_MONO, 15 * ss)
    label = str(FLAVORS[flavor]["label"] or "")
    title = f"VARIANT-1 // {label}" if label else "VARIANT-1"
    tb = draw.textbbox((0, 0), title, font=title_font)
    tw = tb[2] - tb[0]
    draw.text(((w - tw) / 2 - tb[0], 38 * ss - tb[1]), title, font=title_font, fill=(212, 212, 216))

    # Crisp subtle monochrome arrow + progress ticks between (170, 190) and (430, 190).
    ay = 186 * ss
    x_start = 258 * ss
    x_end = 342 * ss
    shaft_color = (113, 113, 122)
    tick_color = (52, 54, 58)

    for tx in range(246 * ss, 355 * ss, 12 * ss):
        if x_start - 4 * ss <= tx <= x_end + 4 * ss:
            continue
        draw.ellipse((tx - ss, ay - ss, tx + ss, ay + ss), fill=tick_color)

    draw.line((x_start, ay, x_end, ay), fill=shaft_color, width=max(2, round(1.75 * ss)))
    head = 9 * ss
    draw.line((x_end - head, ay - head, x_end, ay), fill=shaft_color, width=max(2, round(1.75 * ss)))
    draw.line((x_end - head, ay + head, x_end, ay), fill=shaft_color, width=max(2, round(1.75 * ss)))

    # Subtle bottom caption.
    sub_font = load_font(FONT_MONO, 10 * ss)
    sub = "DRAG TO APPLICATIONS"
    sb = draw.textbbox((0, 0), sub, font=sub_font)
    sw = sb[2] - sb[0]
    draw.text(((w - sw) / 2 - sb[0], 332 * ss - sb[1]), sub, font=sub_font, fill=(82, 82, 91))

    return img.resize((600 * scale, 380 * scale), Image.LANCZOS)


def save_dmg_background_tiff(path: Path, flavor: str = "release") -> None:
    """Write a 2-frame HiDPI TIFF (600x380 @ 72dpi + 1200x760 @ 144dpi)."""
    path.parent.mkdir(parents=True, exist_ok=True)
    frame_1x = render_dmg_background_frame(1, flavor=flavor)
    frame_2x = render_dmg_background_frame(2, flavor=flavor)
    if path.exists():
        path.unlink()
    with TiffImagePlugin.AppendingTiffWriter(str(path), True) as writer:
        frame_1x.save(writer, format="TIFF", dpi=(72, 72), compression="tiff_lzw")
        writer.newFrame()
        frame_2x.save(writer, format="TIFF", dpi=(144, 144), compression="tiff_lzw")
    writer.close = lambda: None  # PIL 11.3 __del__ otherwise re-closes after __exit__


def build_nsis_sidebar(src: Image.Image, flavor: str = "release") -> Image.Image:
    """164x314 dark monochrome 24-bit BMP matching #090a0a + subtle geometric accent."""
    ss = 2
    w, h = 164 * ss, 314 * ss
    base_rgb = tuple(FLAVORS[flavor]["base_rgb"])
    canvas = Image.new("RGBA", (w, h), base_rgb + (255,))
    draw = ImageDraw.Draw(canvas)

    # Subtle geometric grid + vertical rule on the right edge.
    rule_color = (24, 26, 28, 255)
    draw.line((w - ss, 0, w - ss, h), fill=rule_color, width=ss)
    draw.rounded_rectangle(
        (14 * ss, 14 * ss, w - 15 * ss, h - 15 * ss),
        radius=8 * ss,
        outline=(22, 24, 26, 255),
        width=ss,
    )

    # Diagonal geometric corner ticks.
    accent = tuple(FLAVORS[flavor]["accent_rgb"])
    draw.line((22 * ss, 22 * ss, 38 * ss, 22 * ss), fill=(63, 63, 70, 255), width=ss)
    draw.line((22 * ss, 22 * ss, 22 * ss, 38 * ss), fill=(63, 63, 70, 255), width=ss)
    draw.line((22 * ss, h - 23 * ss, 38 * ss, h - 23 * ss), fill=(63, 63, 70, 255), width=ss)
    draw.line((22 * ss, h - 39 * ss, 22 * ss, h - 23 * ss), fill=(63, 63, 70, 255), width=ss)

    # Centered V-1 mark emblem in the upper third.
    mark, _ = extract_foreground_layers(src, flavor=flavor)
    emblem = mark.resize((72 * ss, 72 * ss), Image.LANCZOS)
    canvas.alpha_composite(emblem, ((w - 72 * ss) // 2, 56 * ss))

    # Crisp typography below the emblem.
    title_font = load_font(FONT_MONO, 13 * ss)
    title = "VARIANT-1"
    tb = draw.textbbox((0, 0), title, font=title_font)
    tw = tb[2] - tb[0]
    draw.text(((w - tw) / 2 - tb[0], 144 * ss - tb[1]), title, font=title_font, fill=(228, 228, 231, 255))

    # Subtle accent divider under the wordmark.
    draw.line((54 * ss, 168 * ss, w - 54 * ss, 168 * ss), fill=accent + (180,), width=ss)

    sub_font = load_font(FONT_MONO, 9 * ss)
    label = str(FLAVORS[flavor]["label"] or "DESKTOP")
    sb = draw.textbbox((0, 0), label, font=sub_font)
    sw = sb[2] - sb[0]
    draw.text(((w - sw) / 2 - sb[0], 178 * ss - sb[1]), label, font=sub_font, fill=(113, 113, 122, 255))

    return canvas.convert("RGB").resize((164, 314), Image.LANCZOS)


def build_nsis_header(src: Image.Image, flavor: str = "release") -> Image.Image:
    """150x57 dark monochrome 24-bit BMP for the NSIS wizard header."""
    ss = 2
    w, h = 150 * ss, 57 * ss
    base_rgb = tuple(FLAVORS[flavor]["base_rgb"])
    canvas = Image.new("RGBA", (w, h), base_rgb + (255,))
    draw = ImageDraw.Draw(canvas)

    # Bottom structural hairline + right-aligned mark and wordmark.
    draw.line((0, h - ss, w, h - ss), fill=(24, 26, 28, 255), width=ss)

    mark, _ = extract_foreground_layers(src, flavor=flavor)
    badge = mark.resize((30 * ss, 30 * ss), Image.LANCZOS)
    canvas.alpha_composite(badge, (w - 40 * ss, (h - 30 * ss) // 2))

    font = load_font(FONT_MONO, 10 * ss)
    text = "VARIANT-1"
    tb = draw.textbbox((0, 0), text, font=font)
    tw, th = tb[2] - tb[0], tb[3] - tb[1]
    draw.text((w - 48 * ss - tw - tb[0], (h - th) / 2 - tb[1]), text, font=font, fill=(161, 161, 170, 255))

    return canvas.convert("RGB").resize((150, 57), Image.LANCZOS)


def ico_frame_sizes(path: Path) -> list[int]:
    data = path.read_bytes()
    count = int.from_bytes(data[4:6], "little")
    sizes = []
    for i in range(count):
        entry = data[6 + i * 16 : 6 + (i + 1) * 16]
        w = entry[0] or 256
        sizes.append(w)
    return sorted(set(sizes))


def generate_all(out_dir: Path = BRANDING_DIR, flavor: str = "release") -> list[Path]:
    src = load_source_art(SOURCE_ICON, flavor=flavor)
    out_dir.mkdir(parents=True, exist_ok=True)
    written: list[Path] = []

    # 0. Refresh assets/tray/* raster icons when writing default release branding.
    if flavor == "release" and out_dir.resolve() == BRANDING_DIR.resolve():
        TRAY_DIR.mkdir(parents=True, exist_ok=True)
        rounded_tile = src.copy()
        rounded_tile.putalpha(rounded_mask(1024, 180))
        for tray_name, tray_size in (
            ("icon_1024.png", 1024),
            ("icon_256.png", 256),
            ("icon_64.png", 64),
            ("icon_32.png", 32),
            ("icon_16.png", 16),
            ("icon.png", 64),
        ):
            tray_path = TRAY_DIR / tray_name
            resized = rounded_tile.resize((tray_size, tray_size), Image.LANCZOS)
            save_quantized_png(resized, tray_path)
            written.append(tray_path)
        tray_ico = TRAY_DIR / "icon.ico"
        save_ico(rounded_tile, tray_ico, ICO_SIZES)
        written.append(tray_ico)

    # 1. Windows multi-size ICO (16, 24, 32, 48, 64, 128, 256).
    ico_path = out_dir / "icon.ico"
    win_tile = src.copy()
    win_tile.putalpha(rounded_mask(1024, 180))
    save_ico(build_tight_tile(win_tile, 256, flavor=flavor), ico_path, ICO_SIZES)
    written.append(ico_path)

    # 2. macOS HIG padded 824/1024 ICNS.
    icns_path = out_dir / "icon.icns"
    mac_icon = build_mac_hig_icon(src, flavor=flavor)
    save_icns(mac_icon, icns_path)
    dock_png = out_dir / "icon-mac.png"
    save_quantized_png(mac_icon, dock_png)
    written.extend([icns_path, dock_png])

    # 3. macOS 26 Liquid Glass .icon bundle.
    icon_bundle = out_dir / "VARIANT-1.icon"
    icon_assets = icon_bundle / "Assets"
    icon_assets.mkdir(parents=True, exist_ok=True)
    manifest_path = icon_bundle / "icon.json"
    manifest_path.write_text(build_icon_composer_manifest(flavor=flavor), encoding="utf-8", newline="\n")
    written.append(manifest_path)

    mark_img, mono_img = extract_foreground_layers(src, flavor=flavor)
    mark_path = icon_assets / "mark.png"
    mono_path = icon_assets / "mono.png"
    save_quantized_png(mark_img, mark_path)
    save_quantized_png(mono_img, mono_path)
    # Also mirror mono.png at the bundle root so both VARIANT-1.icon/mono.png
    # and VARIANT-1.icon/Assets/mono.png resolve cleanly.
    root_mono_path = icon_bundle / "mono.png"
    root_mono_path.write_bytes(mono_path.read_bytes())
    written.extend([mark_path, mono_path, root_mono_path])

    # 4. DMG background (HiDPI 1x 600x380 + 2x 1200x760 TIFF) and volume ICNS.
    dmg_bg_path = out_dir / "dmg-background.tiff"
    save_dmg_background_tiff(dmg_bg_path, flavor=flavor)
    written.append(dmg_bg_path)

    dmg_vol_path = out_dir / "dmg-volume.icns"
    save_icns(build_dmg_volume_icon(src, flavor=flavor), dmg_vol_path)
    written.append(dmg_vol_path)

    # 5. NSIS 24-bit dark monochrome bitmaps.
    sidebar_path = out_dir / "nsis-sidebar.bmp"
    build_nsis_sidebar(src, flavor=flavor).save(sidebar_path, format="BMP")
    written.append(sidebar_path)

    header_path = out_dir / "nsis-header.bmp"
    build_nsis_header(src, flavor=flavor).save(header_path, format="BMP")
    written.append(header_path)

    return written


def check_all(out_dir: Path = BRANDING_DIR) -> int:
    problems: list[str] = []

    ico_path = out_dir / "icon.ico"
    if not ico_path.is_file():
        problems.append("icon.ico: missing")
    else:
        got_sizes = ico_frame_sizes(ico_path)
        if got_sizes != ICO_SIZES:
            problems.append(f"icon.ico: sizes {got_sizes} != {ICO_SIZES}")

    for icns_name in ("icon.icns", "dmg-volume.icns"):
        p = out_dir / icns_name
        if not p.is_file():
            problems.append(f"{icns_name}: missing")
        else:
            im = Image.open(p)
            if im.format != "ICNS" or im.size != (1024, 1024):
                problems.append(f"{icns_name}: got {im.format} {im.size}, expected ICNS (1024, 1024)")

    dock_png = out_dir / "icon-mac.png"
    bundle_icon = out_dir / "icon.icns"
    if not dock_png.is_file():
        problems.append("icon-mac.png: missing")
    elif bundle_icon.is_file():
        with Image.open(dock_png) as png, Image.open(bundle_icon) as icns:
            if png.size != icns.size or png.convert("RGBA").tobytes() != icns.convert("RGBA").tobytes():
                problems.append("icon-mac.png: artwork differs from icon.icns")

    bundle = out_dir / "VARIANT-1.icon"
    manifest_file = bundle / "icon.json"
    if not manifest_file.is_file():
        problems.append("VARIANT-1.icon/icon.json: missing")
    else:
        manifest = json.loads(manifest_file.read_text(encoding="utf-8"))
        if "fill-specializations" not in manifest or "groups" not in manifest:
            problems.append("VARIANT-1.icon/icon.json: missing fill-specializations or groups")
    for png_rel in ("Assets/mark.png", "Assets/mono.png", "mono.png"):
        p = bundle / png_rel
        if not p.is_file():
            problems.append(f"VARIANT-1.icon/{png_rel}: missing")
        else:
            im = Image.open(p)
            if im.format != "PNG" or im.size != (1024, 1024):
                problems.append(f"VARIANT-1.icon/{png_rel}: got {im.format} {im.size}")

    tiff_path = out_dir / "dmg-background.tiff"
    if not tiff_path.is_file():
        problems.append("dmg-background.tiff: missing")
    else:
        with Image.open(tiff_path) as tiff:
            n_frames = getattr(tiff, "n_frames", 1)
            if n_frames != 2:
                problems.append(f"dmg-background.tiff: expected 2 frames, got {n_frames}")
            else:
                tiff.seek(0)
                if tiff.size != (600, 380):
                    problems.append(f"dmg-background.tiff[0]: got {tiff.size}, expected (600, 380)")
                tiff.seek(1)
                if tiff.size != (1200, 760):
                    problems.append(f"dmg-background.tiff[1]: got {tiff.size}, expected (1200, 760)")

    for bmp_name, expected_size in (("nsis-sidebar.bmp", (164, 314)), ("nsis-header.bmp", (150, 57))):
        p = out_dir / bmp_name
        if not p.is_file():
            problems.append(f"{bmp_name}: missing")
        else:
            im = Image.open(p)
            if im.format != "BMP" or im.size != expected_size or im.mode != "RGB":
                problems.append(
                    f"{bmp_name}: got {im.format} {im.size} {im.mode}, expected BMP {expected_size} RGB"
                )

    if problems:
        for line in problems:
            print(f"[error] {line}", file=sys.stderr)
        return 1
    print("[ok] all branding assets verified")
    return 0


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--flavor",
        choices=("release", "canary", "dev"),
        default="release",
        help="Optional channel flavor tint/badge (default: release)",
    )
    parser.add_argument(
        "--out",
        type=Path,
        default=BRANDING_DIR,
        help="Output directory (default: assets/branding)",
    )
    parser.add_argument(
        "--check",
        action="store_true",
        help="Verify generated branding assets without writing",
    )
    args = parser.parse_args()
    out_dir = args.out.resolve()
    if args.check:
        sys.exit(check_all(out_dir))
    written = generate_all(out_dir, flavor=args.flavor)
    for path in written:
        rel = path.relative_to(ROOT) if path.is_relative_to(ROOT) else path
        print(f"  wrote {rel} ({path.stat().st_size} bytes)")
    sys.exit(check_all(out_dir))


if __name__ == "__main__":
    main()
