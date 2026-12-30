//! The DSP's 32 kHz samples to the host's rate, by cubic (Catmull-Rom) interpolation.

#[derive(Clone)]
pub struct Resampler {
    rate: f64,
    ratio: f64,
    step: f64,
    /// Where the next output sample falls, in input samples past `history[1]`.
    pos: f64,
    history: [[f32; 2]; 4],
    out: Vec<f32>,
}

impl Resampler {
    pub fn new(rate: u32) -> Self {
        let mut r = Self {
            rate: rate as f64,
            ratio: 1.0,
            step: 0.0,
            pos: 0.0,
            history: [[0.0; 2]; 4],
            out: Vec::new(),
        };
        r.set_ratio(1.0);
        r
    }

    /// Scales the output rate; values outside 0.5..=2 are clamped.
    pub fn set_ratio(&mut self, ratio: f64) {
        self.ratio = if ratio.is_finite() { ratio.clamp(0.5, 2.0) } else { 1.0 };
        self.step = 32_000.0 / (self.rate * self.ratio);
    }

    /// Takes interleaved stereo samples at 32 kHz.
    pub fn push(&mut self, samples: &[i16]) {
        self.out.reserve(2 * ((samples.len() / 2) as f64 / self.step) as usize + 4);
        for frame in samples.chunks_exact(2) {
            let s = [frame[0] as f32 / 32768.0, frame[1] as f32 / 32768.0];
            self.history = [self.history[1], self.history[2], self.history[3], s];
            // Output samples between history[1] and history[2].
            while self.pos < 1.0 {
                let t = self.pos as f32;
                let [p0, p1, p2, p3] = &self.history;
                self.out.extend_from_slice(&std::array::from_fn::<f32, 2, _>(|ch| {
                    let [p0, p1, p2, p3] = [p0[ch], p1[ch], p2[ch], p3[ch]];
                    p1 + 0.5 * t * (p2 - p0 + t * (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3 + t * (3.0 * (p1 - p2) + p3 - p0)))
                }));
                self.pos += self.step;
            }
            self.pos -= 1.0;
        }
    }

    pub fn drain(&mut self, out: &mut Vec<f32>) {
        out.append(&mut self.out);
    }
}
