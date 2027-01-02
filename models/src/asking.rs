//! What a large model is asked when there is no model for some words yet. Its answer is a
//! description like any other, and is checked like one.

use serde_json::{Value, json};

/// The format as in README.md, which the model cannot see otherwise.
pub const INSTRUCTIONS: &str = concat!(
    "You make 3D models that explain things, for people who read a web page and for students. \
You get the words that somebody has selected, and answer with one description of a 3D model as \
JSON. It is shown at once, can be turned, and comes apart into named parts.\n\n\
Make it recognisable and factually right. Use 6 to 16 parts that are worth a name, and cut it \
open where the inside matters. Write names and notes in the language of the selected words, for \
somebody of about 14 years. Say in `simplified` what is not to scale, left out, or uncertain. If \
the words mean several things, take the most likely one. If they name nothing that has a shape, \
show the nearest thing that explains them. Never show a real person, nudity, or wounds; anatomy as \
in a schoolbook is fine. Do not think for long: the person is waiting.\n\n",
    include_str!("../README.md"),
    "\n\nAn example:\n\n",
    include_str!("../library/water-molecule.json")
);

/// In tokens, with what the model thinks before.
pub const LONGEST_ANSWER: u32 = 16_000;

/// Keeps the answer to the fields that there are. `build` checks the rest.
pub fn schema() -> Value {
    let text = || json!({ "type": "string" });
    let number = || json!({ "type": "number" });
    let numbers = || json!({ "type": "array", "items": { "type": "number" } });
    let points =
        || json!({ "type": "array", "items": { "type": "array", "items": { "type": "number" } } });
    let axis = || json!({ "type": "string", "enum": ["x", "y", "z"] });
    let object = |fields: Value, needed: Value| {
        json!({
            "type": "object",
            "properties": fields,
            "required": needed,
            "additionalProperties": false,
        })
    };
    let copies = object(
        json!({
            "count": { "type": "integer" }, "around": axis(), "cut": number(),
            "step": numbers(), "scatter": numbers(), "seed": { "type": "integer" },
        }),
        json!(["count"]),
    );
    let kinds = [
        "ball", "box", "rod", "tube", "ring", "coil", "turned", "flat",
    ];
    let shape = object(
        json!({
            "shape": { "type": "string", "enum": kinds },
            "at": numbers(), "turn": numbers(), "copies": copies, "size": numbers(),
            "radius": number(), "end_radius": number(), "thickness": number(), "wall": number(),
            "cut": number(), "round": number(), "from": numbers(), "to": numbers(),
            "points": points(), "closed": { "type": "boolean" }, "profile": points(),
            "curved": { "type": "boolean" }, "outline": points(), "depth": number(),
            "height": number(), "turns": number(),
        }),
        json!(["shape"]),
    );
    let spin = object(
        json!({ "around": axis(), "speed": number() }),
        json!(["speed"]),
    );
    let finishes = ["plastic", "matte", "metal", "glass", "glow"];
    let part = object(
        json!({
            "name": text(), "note": text(), "color": text(),
            "finish": { "type": "string", "enum": finishes },
            "at": numbers(), "turn": numbers(), "apart": numbers(), "spin": spin,
            "shapes": { "type": "array", "items": shape },
        }),
        json!(["name", "note", "color", "apart", "shapes"]),
    );
    object(
        json!({
            "title": text(), "about": text(), "simplified": text(),
            "parts": { "type": "array", "items": part },
        }),
        json!(["title", "about", "simplified", "parts"]),
    )
}
