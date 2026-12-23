#!/usr/bin/env python3
"""Deterministically generate VARIANT-1 desktop packaging & branding assets.

Usage (from repo root):
    worker\\.venv\\Scripts\\python.exe scripts/dev/generate-icons.py
    worker\\.venv\\Scripts\\python.exe scripts/dev/generate-icons.py --flavor canary
    worker\\.venv\\Scripts\\python.exe scripts/dev/generate-icons.py --flavor dev
    worker\\.venv\\Scripts\\python.exe scripts/dev/generate-icons.py --check

Source of truth:
    Canonical VARIANT-1 V-1 monogram geometry (assets/branding/logo-monogram-dark.svg).
    Also refreshes assets/tray/* raster sizes so taskbar, window and tray match.

Generated outputs in assets/branding/:
    icon.ico                           Windows multi-size ICO (16,24,32,48,64,128,256)
    icon.icns                          macOS HIG 824/1024 padded ICNS
    VARIANT-1.icon/icon.json           macOS 26 Liquid Glass Icon Composer manifest
    VARIANT-1.icon/Assets/mark.png     1024x1024 foreground mark layer
    VARIANT-1.icon/Assets/mono.png     1024x1024 Clear/Tinted monochrome glass layer
"""

from __future__ import annotations

import argparse
import io
import json
import sys
from pathlib import Path
from PIL import Image, ImageChops, ImageDraw, ImageFont

ROOT = Path(__file__).resolve().parents[2]
TRAY_DIR = ROOT / "assets" / "tray"
SOURCE_ICON = TRAY_DIR / "icon_1024.png"
BRANDING_DIR = ROOT / "assets" / "branding"
FONT_MONO = ROOT / "rust" / "desktop" / "fonts" / "GeistMono-Regular.ttf"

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

    icns = out_dir / "icon.icns"
    if not icns.is_file():
        problems.append("icon.icns: missing")
    else:
        with Image.open(icns) as im:
            if im.format != "ICNS" or im.size != (1024, 1024):
                problems.append(f"icon.icns: got {im.format} {im.size}, expected ICNS (1024, 1024)")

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
