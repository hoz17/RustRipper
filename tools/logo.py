"""Draws the logo and writes it to `assets` in all needed formats.

Usage: python tools/logo.py (needs Pillow)

The logo is a tile which a bolt of lightning splits in two parts. The bolt and the letter R are holes, so the background is
seen through them.
"""

import math
import pathlib

from PIL import Image, ImageChops, ImageDraw

FOLDER = pathlib.Path(__file__).resolve().parent.parent / "assets"
SIZE = 512
# The picture is drawn larger and then made smaller, which gives smooth edges.
SCALE = 4
COLOR = (0x04, 0xA2, 0xFF)
TILE = (36, 36, 476, 476, 96)
# The bolt, from the left to the right
BOLT = [(-40, 392), (128, 326), (172, 368), (268, 258), (312, 300), (408, 190), (552, 134)]
# How far the parts are moved from the bolt
SHIFT = (3, 13)
# How much of the tile stays between the bolt and the letter, which would be one hole otherwise
BORDER = 17


def arc(x, y, radius, start, end, steps=48):
    angles = (math.radians(start + (end - start) * step / steps) for step in range(steps + 1))
    return [(x + radius * math.cos(angle), y + radius * math.sin(angle)) for angle in angles]


def tile():
    left, top, right, bottom, radius = TILE
    corners = [(right - radius, top + radius, -90), (right - radius, bottom - radius, 0), (left + radius, bottom - radius, 90), (left + radius, top + radius, 180)]
    return [point for x, y, start in corners for point in arc(x, y, radius, start, start + 90)]


def letter():
    """The outline of the letter and the hole in it."""
    outline = [(158, 124), (278, 124), *arc(278, 206, 82, -90, 58), (382, 396), (302, 396), (246, 288), (226, 288), (226, 396), (158, 396)]
    hole = [(226, 180), (274, 180), *arc(274, 206, 26, -90, 90, 24), (226, 232)]
    return outline, hole


def parts():
    """For each part its area, the area of the letter in it, and the way it is moved."""
    x, y = SHIFT

    def area(edge, border):
        return [(-40, edge), (552, edge), *((x, y + border) for x, y in reversed(BOLT))]

    return [(area(-40, 0), area(-40, -BORDER), (-x, -y)), (area(552, 0), area(552, BORDER), (x, y))]


def write_svg(path):
    def data(points):
        return "M" + "L".join(f"{x:.4g} {y:.4g}" for x, y in points) + "Z"

    outline, hole = letter()
    lines = [f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {SIZE} {SIZE}" fill="#%02x%02x%02x">' % COLOR]
    for index, (area, inner, (x, y)) in enumerate(parts()):
        lines += [
            f'<clipPath id="a{index}"><path d="{data(area)}"/></clipPath>',
            f'<clipPath id="b{index}"><path d="{data(inner)}"/></clipPath>',
            f'<mask id="m{index}"><path fill="#fff" d="M0 0H{SIZE}V{SIZE}H0Z"/>',
            f'<path fill="#000" fill-rule="evenodd" clip-path="url(#b{index})" d="{data(outline)}{data(hole)}"/></mask>',
            f'<g transform="translate({x} {y})"><g clip-path="url(#a{index})"><path mask="url(#m{index})" d="{data(tile())}"/></g></g>',
        ]
    path.write_bytes("\n".join([*lines, "</svg>", ""]).encode())


def draw():
    size = SIZE * SCALE

    def mask(*areas):
        image = Image.new("L", (size, size))
        for index, points in enumerate(areas):
            ImageDraw.Draw(image).polygon([(x * SCALE, y * SCALE) for x, y in points], fill=0 if index else 255)
        return image

    shape = Image.new("L", (size, size))
    for area, inner, (x, y) in parts():
        hole = ImageChops.multiply(mask(*letter()), mask(inner))
        part = ImageChops.subtract(ImageChops.multiply(mask(tile()), mask(area)), hole)
        moved = Image.new("L", (size, size))
        moved.paste(part, (x * SCALE, y * SCALE))
        shape = ImageChops.lighter(shape, moved)
    return shape


def picture(shape, size):
    """All points have the same color, also the ones which cannot be seen. Otherwise the edges can become dark."""
    result = Image.new("RGBA", (size, size), COLOR)
    result.putalpha(shape.resize((size, size), Image.LANCZOS))
    return result


def main():
    FOLDER.mkdir(exist_ok=True)
    write_svg(FOLDER / "logo.svg")
    large = draw()
    sizes = {size: picture(large, size) for size in (16, 20, 24, 32, 40, 48, 64, 128, 256, 512, 1024)}
    sizes[512].save(FOLDER / "logo.png", optimize=True)
    icon = [sizes[size] for size in (16, 20, 24, 32, 40, 48, 64, 128, 256)]
    icon[-1].save(FOLDER / "logo.ico", sizes=[image.size for image in icon], append_images=icon[:-1])
    apple = [sizes[size] for size in (16, 32, 64, 128, 256, 512)]
    sizes[1024].save(FOLDER / "logo.icns", append_images=apple)


if __name__ == "__main__":
    main()
