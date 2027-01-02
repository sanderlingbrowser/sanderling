# Pictures of materials

`guide.py` draws each pattern in its real size: bricks of 21.5 by 7.5 centimetres, basalt blocks of 30
by 16, boards of 14. `make.py prompts.json` lets an image model turn that into something that looks real
(SDXL Lightning in 8 steps, licence OpenRAIL++, and its VAE `sdxl-vae-fp16-fix`). All of the model's
filters reach around the edges, so a picture repeats without a seam. `prompts.json` has, for each
picture, the words, the seeds, the size, and how much the model may change.

`pack.py` makes the one file that the browser fetches: how many pictures there are, the size of each,
and then the JPEGs, in the order of `NAMES` in `src/materials.rs`.

It is made once, on a machine for building, and is not part of Sanderling.
