"""Cuts real posters of the 1890s, from the Library of Congress, into one picture for the walls.

python3 -I posters.py FOLDER OUT.jpg, where FOLDER has the files below from
https://tile.loc.gov/storage-services/service/pnp/cph/3g10000/3g12000/3g12700/3g12759r.jpg and so on.
All were printed in the United States before 1900, so they are in the public domain.
"""
import sys
from PIL import Image

POSTERS = [
    ("3g12759", .15, .07, .85, .93),    # Kellar in his latest mystery, 1898
    ("3g03063", .15, .06, .87, .93),    # Harper's May, Edward Penfield, 1896
    ("3g03061", .085, .09, .86, .96),   # Harper's May, Edward Penfield, 1897
    ("3g02232", .085, .05, .92, .96),   # The Chap-Book, J. C. Leyendecker, 1897
    ("3g10495", .17, .10, .80, .88),    # Barnum & Bailey, daring and dangerous equestrian act
    ("3g07172", .14, .08, .84, .92),    # Narcoti-Cure, Will Bradley, 1895
    ("3g07174", .165, .07, .815, .91),  # The July Century, Charles Woodbury, 1895
    ("3g05655", .07, .05, .82, .92),    # Lost in Siberia, 1896
]
wide, high = 256, 384
all = Image.new("RGB", (wide * 4, high * 2))
for n, (name, *box) in enumerate(POSTERS):
    one = Image.open(f"{sys.argv[1]}/{name}.jpg").convert("RGB")
    one = one.crop([round(a * b) for a, b in zip(box, one.size * 2)])
    all.paste(one.resize((wide, high), Image.LANCZOS), (n % 4 * wide, n // 4 * high))
all.save(sys.argv[2], quality=82)
