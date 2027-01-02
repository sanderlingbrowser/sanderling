# walk

Lays a flat map over the shape of the land, and lets a figure walk on it. Drawn with the same wgpu as
WebGL and WebGPU.

- The caller brings the map (RGBA, Web Mercator) and the heights. This crate loads nothing.
- `find` recognizes a web map by the addresses of what a page has loaded.
- `Town` finds filled black shapes in the map, which are buildings on most old surveys. It follows
  their outlines and puts rows of houses along the streets. Where they stand is the map's own. How a
  row splits into houses, how high they are and what they look like are guesses, and whoever shows
  them has to say so.
- Everything is in metres and true to scale: the figure is 1.76 tall, a house about 7.4 wide.
  Hills have their real height (`Walk::relief`).
- What a building looks like is a short text (`plan.rs` has the words, `guess.txt` many examples):
  floors, walls, roof, bays, shops, signs, towers. Ranges and choices are settled by each house's own
  luck, so no two are the same. A town's text (`times.rs`; `page/san-francisco-1899.txt`) says which
  kinds stand in which district, and describes single places such as Fort Mason. A text holds only
  numbers and words that are checked, never code, so a language model may write it.
- `grow.rs` turns a text into pieces, `letters.rs` paints signs and advertisements. `textures/posters.py`
  cuts real posters of the 1890s for the bills on walls.
- Near houses are grown whole while one walks, far ones are plain bodies with windows painted on. The sun has two
  shadow pictures, one for some metres around the figure and one for the streets around.
- The figure (`figure.rs`) is a stand-in.

Try it

- A picture: `cargo run --release --example picture -- FOLDER OUT.png 1280 720 -122.42 37.795 87 1 8.5 0.1 4.4`
  (longitude, latitude, heading, 0 to stand or 1 to walk or 2 to run, seconds, camera pitch and distance). FOLDER holds
  `map.jpg`, `height.png` (red and green: sixteenths of a metre) and `place.json`, and may hold
  `town.txt` and `posters.jpg`.
- A page for any browser: `page/`, built for `wasm32-unknown-unknown` and `wasm-bindgen --target web`.

Elevation: Mapzen's terrain tiles on AWS. They need the credits listed in
https://github.com/tilezen/joerd/blob/master/docs/attribution.md, by country. Maps of the U.S.
Geological Survey are in the public domain.
