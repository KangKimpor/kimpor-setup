"""Builds the icons from the SVG logos (drawn by make_logo.py): crates/rf-app/assets/rustyfiles.ico and .png for Files, and
assets/icon.ico and .png at the project's root for the Dock.

Every icon size is rendered from vector (no downscaling): the small drawing (no sheet of paper, shadows or light edges) up to
32 px, which is what the taskbar and Explorer show, the full one above. Rendering uses headless Chrome or Edge (transparent
background); packing uses Pillow. Usage: python tools/make_icon.py
"""
import os
import shutil
import subprocess
import tempfile

from PIL import Image

ASSETS = os.path.join(os.path.dirname(__file__), "..", "crates", "rf-app", "assets")
DOCK = os.path.join(os.path.dirname(__file__), "..", "..", "assets")
# full drawing, small drawing, icon, picture
LOGOS = [
    (os.path.join(ASSETS, "rustyfiles.svg"), os.path.join(ASSETS, "rustyfiles-small.svg"), os.path.join(ASSETS, "rustyfiles.ico"), os.path.join(ASSETS, "rustyfiles.png")),
    (os.path.join(DOCK, "dock.svg"), os.path.join(DOCK, "dock-small.svg"), os.path.join(DOCK, "icon.ico"), os.path.join(DOCK, "icon.png")),
]
SIZES = [16, 20, 24, 32, 40, 48, 64, 128, 256]
SMALL_MAX = 32


def browser():
    for p in (
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
    ):
        if os.path.exists(p):
            return p
    raise SystemExit("Chrome or Edge is needed to render the SVG")


def render(svg_path, size, work, exe):
    """One size, rendered by the browser at exactly size x size, transparent."""
    page = os.path.join(work, f"icon-{size}.html")
    with open(svg_path, encoding="utf-8") as f:
        svg = f.read()
    svg = svg.replace("<svg ", f'<svg width="{size}" height="{size}" ', 1)
    with open(page, "w", encoding="utf-8") as f:
        f.write(f"<!doctype html><html><body style='margin:0;background:transparent'>{svg}</body></html>")
    out = os.path.join(work, f"icon-{size}.png")
    subprocess.run(
        [
            exe,
            "--headless=new",
            "--disable-gpu",
            "--hide-scrollbars",
            "--force-device-scale-factor=1",
            f"--user-data-dir={os.path.join(work, 'profile')}",
            "--default-background-color=00000000",
            f"--window-size={size},{size}",
            f"--screenshot={out}",
            "file:///" + page.replace("\\", "/"),
        ],
        check=True,
        capture_output=True,
    )
    return Image.open(out).convert("RGBA").crop((0, 0, size, size))


def main():
    exe = browser()
    work = tempfile.mkdtemp(prefix="rf-icon-")
    try:
        for big, small, out, picture in LOGOS:
            images = [render(small if s <= SMALL_MAX else big, s, work, exe) for s in SIZES]
            biggest = images[-1]
            # each size is its own rendering (Pillow keeps appended images whose size matches)
            # plain BMP frames: every Windows API and tool reads them (some choke on PNG frames); the Dock is a 1 MB program and
            # has always had PNG ones, a sixth of the size
            frames = "png" if out.endswith("icon.ico") else "bmp"
            biggest.save(out, sizes=[(s, s) for s in SIZES], append_images=images[:-1], bitmap_format=frames)
            biggest.save(picture)
            print("wrote", os.path.abspath(out))
    finally:
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    main()
