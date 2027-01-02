"""Draws the logos as SVG: Files (rustyfiles.svg, rustyfiles-small.svg) and the Dock (assets/dock.svg, dock-small.svg at the
project's root). Then run make_icon.py for the .ico files and make_wordmark.py for the name beside the logo.

Files: the whole tile is a K folded from the amber card the folders in the app are made of: the folder's back stands at the left, its two
leaves open to the corners, a sheet of paper looks out. Dark green, the colour of hanging files, shows through the gaps.
The Dock: its row of apps, cropped by the tile, swollen under the pointer by the Dock's own curve (`compute` in src/dock.rs).
The small drawings (up to 32 px) leave out the sheet, the shadows and the light edges, which only blur there.

    python tools/make_logo.py      (nothing to install)
"""
import math
from pathlib import Path

FILES = Path(__file__).resolve().parent.parent
APP = FILES / "crates" / "rf-app" / "assets"
DOCK = FILES.parent / "assets"

GREEN = ("#1d7560", "#08332b")
CARD = ((0, "#ffe597"), (0.5, "#ffd15a"), (1, "#f5b12a"))
SPINE = 344  # where the folder's back ends and its leaves begin


def squircle(cx, cy, r, n):
    """A superellipse, as cubic curves through a few points of it: no flat spots and a short path."""
    steps = 32
    pts, tan = [], []
    for i in range(steps):
        t = 2 * math.pi * (i + 0.5) / steps
        c, s = math.cos(t), math.sin(t)
        pts.append((cx + r * math.copysign(abs(c) ** (2 / n), c), cy + r * math.copysign(abs(s) ** (2 / n), s)))
        k = 2 / n * r * (2 * math.pi / steps) / 3
        tan.append((-k * abs(c) ** (2 / n - 1) * s, k * abs(s) ** (2 / n - 1) * c))
    d = f"M{pts[0][0]:.1f} {pts[0][1]:.1f}"
    for i in range(steps):
        j = (i + 1) % steps
        (x0, y0), (x1, y1), (u, v), (a, b) = pts[i], pts[j], tan[i], tan[j]
        d += f"C{x0 + u:.1f} {y0 + v:.1f} {x1 - a:.1f} {y1 - b:.1f} {x1:.1f} {y1:.1f}"
    return d + "Z"


TILE = squircle(512, 512, 464, 5)


def gradient(name, stops, line=(0, 0, 0, 1), absolute=False):
    x1, y1, x2, y2 = line
    units = ' gradientUnits="userSpaceOnUse"' if absolute else ""
    inner = "".join(f'<stop offset="{s[0]}" stop-color="{s[1]}"' + (f' stop-opacity="{s[2]}"' if len(s) > 2 else "") + "/>" for s in stops)
    return f'<linearGradient id="{name}" x1="{x1}" y1="{y1}" x2="{x2}" y2="{y2}"{units}>{inner}</linearGradient>\n'


def blur(name, by):
    return f'<filter id="{name}" x="-30%" y="-30%" width="160%" height="160%"><feGaussianBlur stdDeviation="{by}"/></filter>\n'


def tile(p, defs, body, small):
    """`p` starts every id, so that two logos can stand in one document."""
    defs = f'<clipPath id="{p}tile"><path d="{TILE}"/></clipPath>\n' + gradient(p + "ground", ((0, GREEN[0]), (1, GREEN[1]))) + defs
    edge = ""
    if not small:
        defs += gradient(p + "edge", ((0, "#fff", 0.42), (0.3, "#fff", 0.06), (1, "#fff", 0.14)))
        edge = f'<path d="{TILE}" fill="none" stroke="url(#{p}edge)" stroke-width="7"/>\n'
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1024 1024">\n<defs>\n{defs}</defs>\n'
        f'<path d="{TILE}" fill="url(#{p}ground)"/>\n<g clip-path="url(#{p}tile)">\n{body}</g>\n{edge}</svg>\n'
    )


def files(small):
    p, x = ("kfs-" if small else "kf-"), SPINE
    defs = gradient(p + "back", CARD)
    defs += gradient(p + "up", ((0, "#c9730a"), (0.28, "#ec9c1d"), (1, "#ffce55")), (430, 600, 930, 80), True)
    defs += gradient(p + "low", ((0, "#f5ac27"), (0.2, "#ffca4e"), (1, "#ffe9a6")), (400, 470, 950, 960), True)
    up = f"M{x - 20} 566V520L812 20H1100V250L600 700Z"
    low = f"M{x - 20} 426H{x + 66}Q{x + 92} 426 {x + 112} 446L1040 1000V1100H724L{x - 20} 668Z"
    back = f"M-10 -10H{x}V1034H-10Z"
    if small:
        body = f'<path d="{up}" fill="url(#{p}up)"/>\n<path d="{low}" fill="url(#{p}low)"/>\n<path d="{back}" fill="url(#{p}back)"/>\n'
        return tile(p, defs, body, True)
    defs += gradient(p + "sheet", ((0, "#a9c9bd"), (0.5, "#f3f8f5"), (1, "#fff")), (400, 520, 700, 0), True)
    defs += blur(p + "soft", 22) + blur(p + "near", 9)
    defs += f'<clipPath id="{p}inup"><path d="{up}"/></clipPath>\n<clipPath id="{p}inboth"><path d="{low}"/><path d="{up}"/></clipPath>\n'
    body = f'<path d="M{x - 20} 600V470L600 0H860Z" fill="url(#{p}sheet)"/>\n'
    body += f'<path d="{up}" fill="#04231d" opacity=".35" filter="url(#{p}near)"/>\n<path d="{up}" fill="url(#{p}up)"/>\n'
    body += f'<g clip-path="url(#{p}inup)"><path d="{low}" fill="#7a3d00" opacity=".55" filter="url(#{p}soft)" transform="translate(6 -10)"/></g>\n'
    body += f'<path d="{low}" fill="url(#{p}low)"/>\n'
    body += f'<g clip-path="url(#{p}inboth)"><path d="{back}" fill="#8a4a00" opacity=".6" filter="url(#{p}soft)" transform="translate(14 0)"/></g>\n'
    body += f'<path d="{back}" fill="url(#{p}back)"/>\n'
    body += f'<path d="M{x - 3} 0V1024" stroke="#fff6d8" stroke-opacity=".75" stroke-width="6"/>\n'
    body += f'<path d="M{x + 98} 436L1030 996" stroke="#fff6d8" stroke-opacity=".6" stroke-width="5"/>\n'
    return tile(p, defs, body, False)


def dock(small):
    p = "kds-" if small else "kd-"
    icon, feet, most, pointer = 210, 770, 2.2, 0.35
    defs = gradient(p + "near", CARD) + gradient(p + "next", ((0, "#ffce55"), (1, "#e08f12"))) + gradient(p + "far", ((0, "#fff"), (1, "#c6ddd3")))
    defs += gradient(p + "shelf", ((0, "#fff"), (1, "#9fd0bf"))) + ("" if small else blur(p + "soft", 9))
    sizes = [icon * (1 + (most - 1) * math.cos(min(abs(i - pointer) / 2, 1) * math.pi / 2) ** 2) for i in range(-2, 3)]
    wide = [s * 1.16 for s in sizes]
    top = feet - icon * 1.02 - 34
    body = f'<path d="M0 {top:.0f}H1024V{feet + 66}H0Z" fill="url(#{p}shelf)" opacity=".2"/>\n'
    if not small:
        body += f'<path d="M0 {top:.0f}H1024" stroke="#fff" stroke-opacity=".5" stroke-width="5"/>\n'
    x = 512 - sum(wide[:2]) - wide[2] / 2
    for size, width, fill in zip(sizes, wide, ("far", "far", "near", "next", "far")):
        cx, x = x + width / 2, x + width
        if cx + size / 2 < 40 or cx - size / 2 > 984:
            continue  # outside the tile
        d = squircle(cx, feet - size / 2, size / 2, 4.8)
        if not small:
            body += f'<path d="{d}" fill="#03201a" opacity=".45" filter="url(#{p}soft)" transform="translate(0 14)"/>\n'
        body += f'<path d="{d}" fill="url(#{p}{fill})"/>\n'
    return tile(p, defs, body, small)


if __name__ == "__main__":
    for path, svg in (
        (APP / "rustyfiles.svg", files(False)),
        (APP / "rustyfiles-small.svg", files(True)),
        (DOCK / "dock.svg", dock(False)),
        (DOCK / "dock-small.svg", dock(True)),
    ):
        path.write_text(svg, encoding="utf-8", newline="\n")
        print("wrote", path, len(svg))
