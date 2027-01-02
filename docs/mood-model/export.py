"""Writes model.bin for src/mood/classify.rs out of net.pt."""
import struct, sys, numpy as np, torch
state, words = torch.load("net.pt", weights_only=False)
get = lambda name: state[name].numpy().astype("f4")
e = get("e.weight"); step = float(np.abs(e).max() / 127)
# Few numbers are that large, so cutting them gives the others finer steps.
step = min(step, float(np.quantile(np.abs(e), .9999) / 127))
rows = np.clip(np.round(e / step), -127, 127).astype("i1")
assert rows.shape == (len(words) + 1, 64) and not any("\n" in w for w in words)
text = "\n".join(words).encode()
with open(sys.argv[1], "wb") as f:
    f.write(struct.pack("<I", len(text)) + text + rows.tobytes() + struct.pack("<f", step))
    for name in "a", "b", "o":
        f.write(get(name + ".weight").tobytes() + get(name + ".bias").tobytes())
