//! Notices that a picture shows a human, or something that looks like one: the picture half of
//! TinyCLIP-ViT-8M-16 by Microsoft (MIT, 8 million numbers), and one row of numbers of our own,
//! learned from pictures that our picture model drew of humans and of animals, robots and things
//! in the same clothes. It is often right and not always.

use crate::eye::small;
use crate::numbers::{Model, Stopped, add, attend, each, gelu};

const SIDE: usize = 224;
const ACROSS: usize = SIDE / 16;
const WIDE: usize = 256;
const LAYERS: usize = 10;

/// Above 0 it is more likely a human than not. The picture is a square of RGB rows, 0 to 1.
pub fn human(model: &Model, picture: &[f32]) -> Result<f32, Stopped> {
    let notes = notes(model, picture)?;
    Ok(model.linear("people", &notes, notes.len())[0])
}

/// What the model notes about the picture, with a length of 1.
pub fn notes(model: &Model, picture: &[f32]) -> Result<Vec<f32>, Stopped> {
    const MIDDLE: [f32; 3] = [0.481_454_66, 0.457_827_5, 0.408_210_73];
    const SPREAD: [f32; 3] = [0.268_629_54, 0.261_302_58, 0.275_777_11];
    let picture = small(picture, SIDE);
    let mut patches = Vec::with_capacity(picture.len());
    for i in 0..ACROSS * ACROSS {
        for j in 0..3 * 256 {
            let (y, x, c) = (i / ACROSS * 16 + j / 16 % 16, i % ACROSS * 16 + j % 16, j / 256);
            patches.push((picture[(y * SIDE + x) * 3 + c] - MIDDLE[c]) / SPREAD[c]);
        }
    }
    let name = |n: &str| format!("vision_model.{n}");
    let mut x = model.get(&name("embeddings.class_embedding"));
    x.extend(model.linear(&name("embeddings.patch_embedding"), &patches, 768));
    add(&mut x, &model.get(&name("embeddings.position_embedding.weight")));
    // That is how its makers spell it.
    let mut x = model.level(&name("pre_layrnorm"), &x, 1e-5);
    for layer in 0..LAYERS {
        model.go_on()?;
        let name = |n: &str| format!("vision_model.encoder.layers.{layer}.{n}");
        let y = model.level(&name("layer_norm1"), &x, 1e-5);
        let [q, k, v] = ["q", "k", "v"]
            .map(|n| model.linear(&name(&format!("self_attn.{n}_proj")), &y, WIDE));
        let y = attend(&q, &k, &v, 4, 0.125, None);
        add(&mut x, &model.linear(&name("self_attn.out_proj"), &y, WIDE));
        let y = model.level(&name("layer_norm2"), &x, 1e-5);
        let mut y = model.linear(&name("mlp.fc1"), &y, WIDE);
        each(&mut y, gelu);
        add(&mut x, &model.linear(&name("mlp.fc2"), &y, WIDE * 4));
    }
    let y = model.level(&name("post_layernorm"), &x[..WIDE], 1e-5);
    let mut y = model.linear("visual_projection", &y, WIDE);
    let long = y.iter().map(|v| v * v).sum::<f32>().sqrt().max(1e-9);
    each(&mut y, |v| v / long);
    Ok(y)
}
