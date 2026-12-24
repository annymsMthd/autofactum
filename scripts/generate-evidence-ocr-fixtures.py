"""Generate synthetic PNG/WebP OCR fixtures (requires Pillow and DejaVu Sans)."""
import sys
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont

output = Path(sys.argv[1])
output.mkdir(parents=True, exist_ok=True)
font = ImageFont.truetype("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf", 54)
for mode, foreground, background in [
    ("opaque", (0, 0, 0, 255), (255, 255, 255, 255)),
    ("alpha-on-white", (0, 0, 0, 255), (0, 0, 0, 0)),
    ("alpha-on-black", (255, 255, 255, 255), (255, 255, 255, 0)),
]:
    for label, text in [
        ("clean", "REVIEW PREVIEW READY"),
        ("secret", "SYNTHETIC PRIVATE MARKER"),
    ]:
        # Draw into the alpha mask so the glyph is invisible against the
        # opposite background, including at antialiased edges.
        size = (1000, 180)
        mask = Image.new("L", size)
        ImageDraw.Draw(mask).text((45, 55), text, font=font, fill=255)
        image = Image.new("RGBA", size, foreground)
        image.putalpha(mask)
        composite = Image.alpha_composite(Image.new("RGBA", size, background), image)
        if mode == "opaque":
            composite = composite.convert("RGB")
        composite.save(output / f"{mode}-{label}.png")
        composite.save(output / f"{mode}-{label}.webp", lossless=True)
