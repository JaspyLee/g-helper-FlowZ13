//! Adaptive fractional linear resampler tracking smoothed ring-buffer fill around ~25 ms
//! (1200 samples @ 48 kHz) to eliminate Bluetooth <-> Windows WASAPI clock drift.

use super::opus::SpscRing;
use super::protocol::OPUS_SAMPLE_RATE;

pub const TARGET_FILL_SAMPLES: f32 = 1200.0; // 25 ms @ 48 kHz

pub struct DriftResampler {
    in_rate: f32,
    out_rate: f32,
    s0: f32,
    s1: f32,
    frac: f32,
    primed: bool,
    avg_fill: f32,
    ratio: f32,
}

impl DriftResampler {
    pub fn new(out_rate: u32) -> Self {
        Self {
            in_rate: OPUS_SAMPLE_RATE as f32,
            out_rate: out_rate.max(8_000) as f32,
            s0: 0.0,
            s1: 0.0,
            frac: 0.0,
            primed: false,
            avg_fill: TARGET_FILL_SAMPLES,
            ratio: 1.0,
        }
    }

    pub fn current_ratio(&self) -> f32 {
        self.ratio
    }

    pub fn fill_ms(&self) -> f32 {
        (self.avg_fill / self.in_rate) * 1000.0
    }

    /// Pulls `out_frames` mono `f32` samples from `ring`, adapting playback rate smoothly.
    pub fn render_mono<const N: usize>(&mut self, ring: &SpscRing<N>, out: &mut [f32]) {
        let cur_fill = ring.len() as f32;
        self.avg_fill = self.avg_fill * 0.96 + cur_fill * 0.04;

        let err = (self.avg_fill - TARGET_FILL_SAMPLES) / TARGET_FILL_SAMPLES;
        let target_ratio = (1.0 + err * 0.012).clamp(0.985, 1.015);
        self.ratio = self.ratio * 0.90 + target_ratio * 0.10;

        if !self.primed {
            if cur_fill < 480.0 {
                out.fill(0.0);
                return;
            }
            self.s0 = ring.pop_one().unwrap_or(0.0);
            self.s1 = ring.pop_one().unwrap_or(self.s0);
            self.frac = 0.0;
            self.primed = true;
        }

        let step = (self.in_rate / self.out_rate) * self.ratio;
        for sample in out.iter_mut() {
            while self.frac >= 1.0 {
                self.frac -= 1.0;
                self.s0 = self.s1;
                if let Some(next) = ring.pop_one() {
                    self.s1 = next;
                } else {
                    self.s1 *= 0.92;
                }
            }
            *sample = self.s0 + (self.s1 - self.s0) * self.frac;
            self.frac += step;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drift_resampler_tracks_fill_and_outputs_continuous_audio() {
        let ring: SpscRing<4096> = SpscRing::new();
        let input: Vec<f32> = (0..1800).map(|i| (i as f32 * 0.05).sin() * 0.5).collect();
        ring.push_slice(&input);

        let mut rs = DriftResampler::new(48_000);
        let mut out = [0.0f32; 480];
        rs.render_mono(&ring, &mut out);
        let peak = out.iter().map(|s| s.abs()).fold(0.0f32, f32::max);
        assert!(peak > 0.3, "expected non-silent resampled output, peak={peak}");
        assert!((0.985..=1.015).contains(&rs.current_ratio()));
    }
}
