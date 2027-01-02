//! A tiny neural network that says how likely the link under the mouse is pressed within the next
//! two seconds. `tools/next-page` trains it and writes `weights.rs`.

use super::hand::{INPUTS, Inputs};
use super::weights::{DEVIATIONS, HIDDEN, LINE, MEANS, OUT, UNITS};

/// From 0 to 1.
pub fn chance(inputs: &Inputs) -> f32 {
    let inputs: Inputs =
        std::array::from_fn(|index| (inputs[index] - MEANS[index]) / DEVIATIONS[index]);
    let weigh = |weights: &[f32; INPUTS + 1]| {
        let sum: f32 = inputs.iter().zip(weights).map(|(input, weight)| input * weight).sum();
        sum + weights[INPUTS]
    };
    let hidden: f32 = (0..HIDDEN).map(|unit| weigh(&UNITS[unit]).tanh() * OUT[unit]).sum();
    1.0 / (1.0 + (-(weigh(&LINE) + hidden)).exp())
}
