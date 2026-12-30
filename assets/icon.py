"""Dibuja el icono: la misma onda en A y en B, con B corrida. Uso: python assets/icon.py (pide Pillow)."""
from pathlib import Path
from PIL import Image, ImageDraw

BACK, A, B = (20, 24, 34), (102, 226, 214), (255, 190, 104)
WAVE = [0.45, 1.0, 0.65, 0.85, 0.35]


def draw(size):
    k = 16
    n = size * k
    im = Image.new("RGBA", (n, n))
    d = ImageDraw.Draw(im)
    d.rounded_rectangle((0, 0, n - 1, n - 1), n * 0.2, BACK)
    if size < 32:
        # Tan chico no caben ondas: dos bloques corridos, en píxeles enteros.
        u = size / 16
        for color, x, y in ((A, 2, 3), (B, 5, 9)):
            x0, y0 = round(x * u), round(y * u)
            w, h = round(9 * u), round(4 * u)
            box = (x0 * k, y0 * k, (x0 + w) * k - 1, (y0 + h) * k - 1)
            d.rounded_rectangle(box, k * u, color)
    else:
        step, thick, tall = n * 0.125, n * 0.08, n * 0.34
        for color, shift, y in ((A, 0, 0.3), (B, 1, 0.7)):
            for i, v in enumerate(WAVE):
                x = n / 2 + (i + shift - 2.5) * step
                h = tall * v / 2
                box = (x - thick / 2, n * y - h, x + thick / 2, n * y + h)
                d.rounded_rectangle(box, thick / 2, color)
    return im.resize((size, size), Image.Resampling.LANCZOS)


if __name__ == "__main__":
    here = Path(__file__).parent
    sizes = [16, 20, 24, 32, 40, 48, 64, 128, 256]
    all_sizes = [draw(s) for s in sizes]
    all_sizes[-1].save(here / "icon.png", optimize=True)
    all_sizes[-1].save(here / "icon.ico", sizes=[(s, s) for s in sizes], append_images=all_sizes[:-1])
