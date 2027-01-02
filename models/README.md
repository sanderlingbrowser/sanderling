# 3D models as text

`sanderling-models` reads a description of a 3D model, checks it, and turns it into triangles. The page at `sanderling://model/` (`src/model_page/`) shows it: it can be turned and taken apart, and each part has a name. The models in `library/` come with the browser; `src/library.rs` says which words on a page lead to them.

A description is JSON with names, numbers and words, never code. Whatever is wrong or too large in it is refused with a reason.

## Rules

- y is up, z points to the viewer, x to the right. Angles are in degrees. Any size will do: the model is fitted into the view.
- `title`, `about` (one or two sentences), `simplified` (what is not to scale or left out), and `parts`, 1 to 60.
- A part has a `name`, a `note` (what it does, one or two sentences), a `color` (`#rrggbb`), a `finish` (`plastic`, `matte`, `metal`, `glass` or `glow`), and `shapes`. It can have:
  - `at` and `turn`: where the whole part is, and its turn around x, then y, then z
  - `apart`: how far it moves when the model is taken apart. Choose it so that the parts end up beside each other.
  - `spin`: `{"around": "y", "speed": 90}`, degrees in a second around the part's own `at`
- Each shape has its kind in `shape`, and can have `at` and `turn`:

| `shape` | What it needs | What it can have |
| --- | --- | --- |
| `ball` | `radius`, or `size` `[x, y, z]` with three radii | `wall`, `cut` |
| `box` | `size` `[x, y, z]`, the whole lengths | `round` |
| `rod` | `from`, `to`, `radius` | `end_radius` |
| `tube` | `points` `[[x, y, z], …]`, which it goes through in a curve, `radius` | `end_radius`, `closed` |
| `ring` | `radius`, `thickness`; lies flat around y | |
| `coil` | `radius`, `thickness`, `height`, `turns`; stands along y | |
| `turned` | `profile` `[[distance from the y axis, height], …]`, turned around y as on a lathe | `wall`, `cut`, `curved` |
| `flat` | `outline` `[[x, y], …]`, `depth` along z | `curved` |

- `wall` makes something hollow, with this thickness. `cut` takes away that many degrees of the round, in the middle of the side towards z, so that one can look inside.
- `copies`: `{"count": 12, "around": "y"}` spreads copies evenly around an axis of the part (with `cut`, not where a cut is; the shape itself then is on the side towards z). `{"count": 5, "step": [0, 0.2, 0]}` puts them in a row. `{"count": 80, "scatter": [1, 0.1, 1], "seed": 3}` strews them in a ball with these radii.

## Trying one

`cargo run --release -p sanderling-models --example check -- model.json`
