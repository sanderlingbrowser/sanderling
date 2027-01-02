//! A tiny network: N numbers in, one chance out. Without hidden units it is a logistic regression.
use crate::hand::INPUTS as N;
use crate::sim::Rng;
pub struct Net { hidden: usize, w: Vec<f32>, mean: [f32; N], dev: [f32; N] }
fn sigmoid(x: f32) -> f32 { 1. / (1. + (-x).exp()) }
impl Net {
    pub fn size(&self) -> usize { self.w.len() }
    /// Returns the chance and the values of the hidden units.
    fn forward(&self, x: &[f32; N], h: &mut [f32]) -> f32 {
        let (line, rest) = self.w.split_at(N + 1);
        let mut out = line[N] + x.iter().zip(line).map(|(a, b)| a * b).sum::<f32>();
        for (k, unit) in rest.chunks_exact(N + 2).enumerate() {
            h[k] = (unit[N] + x.iter().zip(unit).map(|(a, b)| a * b).sum::<f32>()).tanh();
            out += h[k] * unit[N + 1];
        }
        sigmoid(out)
    }
    fn norm(&self, x: &[f32; N]) -> [f32; N] { std::array::from_fn(|i| (x[i] - self.mean[i]) / self.dev[i]) }
    pub fn chance(&self, x: &[f32; N]) -> f32 { self.forward(&self.norm(x), &mut vec![0.; self.hidden]) }
    pub fn train(data: &[([f32; N], f32)], hidden: usize, rounds: usize) -> Self {
        let mut r = Rng(99);
        let n = data.len() as f32;
        let mean = std::array::from_fn(|i| data.iter().map(|d| d.0[i]).sum::<f32>() / n);
        let dev = std::array::from_fn(|i: usize| { let m: f32 = mean[i]; (data.iter().map(|d| (d.0[i] - m).powi(2)).sum::<f32>() / n).sqrt().max(1e-4) });
        let mut net = Self { hidden, w: (0..N + 1 + hidden * (N + 2)).map(|_| r.normal() * 0.2).collect(), mean, dev };
        let size = net.w.len();
        let (mut m, mut v, mut g, mut h) = (vec![0f32; size], vec![0f32; size], vec![0f32; size], vec![0f32; hidden]);
        let steps = (data.len() * rounds / 64).min(60_000);
        for step in 1..=steps {
            g.fill(0.);
            for _ in 0..64 {
                let (x, y) = &data[(r.next() * n) as usize % data.len()];
                let x = net.norm(x);
                let d = (net.forward(&x, &mut h) - y) / 64.;
                for i in 0..N { g[i] += d * x[i] }
                g[N] += d;
                for k in 0..hidden {
                    let at = N + 1 + k * (N + 2);
                    let back = d * net.w[at + N + 1] * (1. - h[k] * h[k]);
                    for i in 0..N { g[at + i] += back * x[i] }
                    g[at + N] += back; g[at + N + 1] += d * h[k];
                }
            }
            let rate = 0.01 * (1. - step as f32 / (steps + 1) as f32);
            for i in 0..size {
                m[i] = 0.9 * m[i] + 0.1 * g[i]; v[i] = 0.999 * v[i] + 0.001 * g[i] * g[i];
                let (a, b) = (1. - 0.9f32.powi(step as i32), 1. - 0.999f32.powi(step as i32));
                net.w[i] -= rate * (m[i] / a) / ((v[i] / b).sqrt() + 1e-8);
            }
        }
        net
    }
    /// The file that the browser uses.
    pub fn source(&self) -> String {
        let list = |values: &[f32]| format!("[{}]", values.iter().map(|v| format!("{v:?}")).collect::<Vec<_>>().join(", "));
        let (line, rest) = self.w.split_at(N + 1);
        let units: Vec<_> = rest.chunks_exact(N + 2).map(|unit| list(&unit[..=N])).collect();
        let out: Vec<_> = rest.chunks_exact(N + 2).map(|unit| unit[N + 1]).collect();
        format!("// Written by `tools/next-page`. Do not change by hand.\nuse super::hand::INPUTS;\n\npub const HIDDEN: usize = {};\npub const MEANS: [f32; INPUTS] = {};\npub const DEVIATIONS: [f32; INPUTS] = {};\npub const LINE: [f32; INPUTS + 1] = {};\npub const UNITS: [[f32; INPUTS + 1]; HIDDEN] = [{}];\npub const OUT: [f32; HIDDEN] = {};\n",
            self.hidden, list(&self.mean), list(&self.dev), list(line), units.join(", "), list(&out))
    }
}
