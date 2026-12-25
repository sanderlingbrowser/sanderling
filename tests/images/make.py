"""Makes the pictures that tests/images.rs decodes, each with a PNG of the pixels that libwebp or
libjpeg gets from it. Needs Pillow and numpy."""
import pathlib

import numpy
from PIL import Image

here = pathlib.Path(__file__).parent
random = numpy.random.default_rng(1)


def picture(width, height):
    """Smooth areas, sharp edges and noise, so that all filters of the format are used."""
    y, x = numpy.mgrid[0:height, 0:width]
    pixels = numpy.stack([x * 255 // width, y * 255 // height, (x + y) * 2 % 256], axis=-1)
    pixels[(x // 13 + y // 11) % 5 == 0] = [250, 20, 60]
    noisy = (x > width // 2) & (y > height // 2)
    pixels[noisy] = random.integers(0, 256, (int(noisy.sum()), 3))
    alpha = numpy.clip((x - y) * 4 + 128, 0, 255)
    return numpy.dstack([pixels, alpha]).astype("uint8")


def save(name, image, **options):
    image.save(here / name, **options)
    decoded = Image.open(here / name)
    decoded.convert("RGBA").save(here / (name + ".png"))


opaque = Image.fromarray(picture(101, 75)[..., :3])
save("lossy.webp", opaque, quality=60)
save("lossy-rough.webp", opaque, quality=5)
save("lossy-fine.webp", opaque, quality=98)
save("lossless.webp", opaque, lossless=True)
save("one-pixel.webp", opaque.crop((0, 0, 1, 1)), quality=60)
save("narrow.webp", opaque.crop((0, 0, 2, 75)), quality=60)
save("alpha.webp", Image.fromarray(picture(67, 98)), quality=70)
save("photo.jpg", opaque, quality=85)
save("gray.jpg", opaque.convert("L"), quality=85)
