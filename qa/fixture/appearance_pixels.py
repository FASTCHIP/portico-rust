"""Measure actual GUI text in tight, background-only label ROIs of an owned HWND.

Caller supplies a stable label (not a button border, glyph icon or caret), unchanged
text, same DPI and palette. Never process other windows or credential fields.
"""
from PIL import Image, ImageChops


def label_ink(image, bg, fg):
    rgb = image.convert('RGB')
    if rgb.width < 2 or rgb.height < 2:
        raise ValueError('empty label crop')
    direction = tuple(f - b for f, b in zip(fg, bg))
    span = sum(d * d for d in direction)
    if span < 64:
        raise ValueError('palette lacks usable contrast')
    # Projection onto the fg-bg segment includes antialiased edge pixels.
    raw = rgb.tobytes()
    hits = bytearray(rgb.width * rgb.height)
    ink = 0.0
    for pos, px in enumerate(zip(raw[::3], raw[1::3], raw[2::3])):
        dot = sum((v - b) * d for v, b, d in zip(px, bg, direction)) / span
        if dot < 0.10 or dot > 1.18:
            continue
        residual = max(abs(v - (b + dot*d)) for v, b, d in zip(px, bg, direction))
        if residual > 18:
            continue
        hits[pos] = 255
        ink += min(1.0, dot)
    mask = Image.frombytes('L', rgb.size, bytes(hits))
    bounds = mask.getbbox()
    if bounds is None or ink < 4:
        raise ValueError('no measurable label ink')
    x, y, x1, y1 = bounds
    return {'width': x1-x, 'height': y1-y, 'ink': round(ink, 3), 'bounds': list(bounds)}


def _check():
    from PIL import ImageDraw
    bg, fg = (0, 0, 0), (50, 150, 90)
    def pattern(width, shift=0):
        img = Image.new('RGB', (40, 28), bg)
        draw = ImageDraw.Draw(img)
        for x in [5, 15, 25]:
            draw.rectangle((x+shift, 3, x+shift+width-1, 21), fill=fg)
        return label_ink(img, bg, fg)
    thin, bold, translated = pattern(1), pattern(3), pattern(1, 2)
    assert thin['height'] == bold['height'] and thin['ink'] < bold['ink']
    assert translated['ink'] == thin['ink'] and translated['width'] == thin['width']
    try:
        label_ink(Image.new('RGB', (20, 20), bg), bg, fg)
    except ValueError:
        pass
    else:
        raise RuntimeError('blank crop accepted')
    print('appearance pixel measurement selfcheck passed (synthetic only)')


if __name__ == '__main__':
    _check()
