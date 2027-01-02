"""pack.py OUT.bin FOLDER: the JPEGs of FOLDER in the order that src/materials.rs has."""
import struct, sys
names = "street boards party brick roof walk stone earth grass shop".split()
files = [open(f"{sys.argv[2]}/{name}.jpg", "rb").read() for name in names]
with open(sys.argv[1], "wb") as out:
    out.write(struct.pack(f"<{len(files) + 1}I", len(files), *map(len, files)))
    out.writelines(files)
