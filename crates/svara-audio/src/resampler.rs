//! Pure-Rust channel mixing and streaming linear interpolation resampling with anti-alias LPF.

/// Convert interleaved f32 audio from `in_ch` to `out_ch` (1 or 2) channels.
pub fn convert_channels_f32(input: &[f32], in_ch: u16, out_ch: u16) -> Vec<f32> {
    let in_ch = (in_ch as usize).max(1);
    let out_ch = (out_ch as usize).clamp(1, 2);
    if in_ch == out_ch {
        return input.to_vec();
    }
    let n_frames = input.len() / in_ch;
    let mut out = Vec::with_capacity(n_frames * out_ch);
    for frame in input.chunks_exact(in_ch).take(n_frames) {
        match (in_ch, out_ch) {
            (1, 2) => {
                out.push(frame[0]);
                out.push(frame[0]);
            }
            (2, 1) => out.push((frame[0] + frame[1]) * 0.5),
            (_, 1) => out.push(frame.iter().sum::<f32>() / in_ch as f32),
            (_, _) => {
                out.push(frame[0]);
                out.push(frame[1.min(in_ch - 1)]);
            }
        }
    }
    out
}

#[derive(Clone, Copy)]
struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
}

impl Biquad {
    fn lowpass(sample_rate: u32, cutoff_hz: f64) -> Self {
        let w0 = 2.0 * std::f64::consts::PI * cutoff_hz / sample_rate as f64;
        let cos_w0 = w0.cos();
        let sin_w0 = w0.sin();
        let alpha = sin_w0 / (2.0 * std::f64::consts::FRAC_1_SQRT_2);
        let a0 = 1.0 + alpha;
        Self {
            b0: ((1.0 - cos_w0) / 2.0 / a0) as f32,
            b1: ((1.0 - cos_w0) / a0) as f32,
            b2: ((1.0 - cos_w0) / 2.0 / a0) as f32,
            a1: (-2.0 * cos_w0 / a0) as f32,
            a2: ((1.0 - alpha) / a0) as f32,
        }
    }

    fn process(&self, x: f32, z1: &mut f32, z2: &mut f32) -> f32 {
        let y = self.b0 * x + *z1;
        *z1 = self.b1 * x - self.a1 * y + *z2;
        *z2 = self.b2 * x - self.a2 * y;
        y
    }
}

/// Streaming linear-interpolation resampler producing a fixed channel count.
pub struct Resampler {
    in_rate: u32,
    out_rate: u32,
    channels: usize,
    pos: f64,
    tail: Vec<f32>,
    lpf: Option<Biquad>,
    z1: Vec<f32>,
    z2: Vec<f32>,
}

impl Resampler {
    pub fn new(in_rate: u32, out_rate: u32, channels: u16) -> Self {
        let in_rate = in_rate.max(1);
        let out_rate = out_rate.max(1);
        let channels = (channels as usize).clamp(1, 2);
        let lpf = if out_rate < in_rate {
            Some(Biquad::lowpass(in_rate, out_rate as f64 * 0.45))
        } else {
            None
        };
        Self {
            in_rate,
            out_rate,
            channels,
            pos: 0.0,
            tail: Vec::new(),
            lpf,
            z1: vec![0.0; channels],
            z2: vec![0.0; channels],
        }
    }

    pub fn reset(&mut self) {
        self.pos = 0.0;
        self.tail.clear();
        self.z1.fill(0.0);
        self.z2.fill(0.0);
    }

    pub fn in_rate_value(&self) -> u32 {
        self.in_rate
    }

    /// Process interleaved f32 input (in `in_channels` channels) into resampled output.
    pub fn process(&mut self, input: &[f32], in_channels: u16) -> Vec<f32> {
        let converted = convert_channels_f32(input, in_channels, self.channels as u16);
        self.process_converted(&converted, false)
    }

    fn process_converted(&mut self, samples: &[f32], flush: bool) -> Vec<f32> {
        let ch = self.channels;
        let mut buf = std::mem::take(&mut self.tail);
        buf.reserve(samples.len() + ch);
        for (i, &x) in samples.iter().enumerate() {
            let c = i % ch;
            let y = match &self.lpf {
                Some(lpf) => lpf.process(x, &mut self.z1[c], &mut self.z2[c]),
                None => x,
            };
            buf.push(y);
        }
        if flush {
            // Duplicate last available frame so the final partial interval can be emitted.
            let last = if buf.len() >= ch {
                buf[buf.len() - ch..].to_vec()
            } else {
                vec![0.0; ch]
            };
            buf.extend_from_slice(&last);
        }

        let n_frames = buf.len() / ch;
        let ratio = self.in_rate as f64 / self.out_rate as f64;
        let mut out = Vec::with_capacity((n_frames as f64 / ratio) as usize * ch + ch);
        while self.pos + 1.0 < n_frames as f64 {
            let idx = self.pos.floor() as usize;
            let frac = (self.pos - idx as f64) as f32;
            let base0 = idx * ch;
            let base1 = (idx + 1) * ch;
            for c in 0..ch {
                out.push(buf[base0 + c] * (1.0 - frac) + buf[base1 + c] * frac);
            }
            self.pos += ratio;
        }

        let consumed = (self.pos.floor() as usize).min(n_frames);
        self.tail = buf[consumed * ch..].to_vec();
        self.pos -= consumed as f64;
        out
    }

    /// Drain any remaining buffered fraction of a frame.
    pub fn flush(&mut self) -> Vec<f32> {
        let tail = self.tail.clone();
        if tail.is_empty() {
            return Vec::new();
        }
        self.process_converted(&[], true)
    }

    /// Convert interleaved i16 input and return interleaved i16 output.
    pub fn process_i16(&mut self, input: &[i16], in_channels: u16) -> Vec<i16> {
        let f: Vec<f32> = input.iter().map(|&s| s as f32 / 32768.0).collect();
        self.process(&f, in_channels)
            .into_iter()
            .map(|s| (s.clamp(-1.0, 1.0) * 32767.0).round() as i16)
            .collect()
    }

    pub fn flush_i16(&mut self) -> Vec<i16> {
        self.flush()
            .into_iter()
            .map(|s| (s.clamp(-1.0, 1.0) * 32767.0).round() as i16)
            .collect()
    }
}
