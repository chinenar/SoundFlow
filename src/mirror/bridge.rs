//! A bounded stereo bridge between two independent WASAPI device clocks.
//! No allocation, locking, logging or device queries on the callbacks.
use crossbeam_queue::ArrayQueue;
use std::sync::Arc;

type Frame = [f32; 2];

pub struct Inlet {
    queue: Arc<ArrayQueue<Frame>>,
    channels: usize,
}
pub struct Outlet {
    queue: Arc<ArrayQueue<Frame>>,
    channels: usize,
    ratio: f64,
    phase: f64,
    current: Option<Frame>,
    next: Option<Frame>,
    cushion: usize,
    delay: usize,
    target: f64,
    skew: f64,
    gain: f32,
    ramp: f32,
}

pub fn bridge(input_hz: u32, from: u16, output_hz: u32, to: u16) -> (Inlet, Outlet) {
    let queue = Arc::new(ArrayQueue::new(input_hz as usize * 120 / 1000));
    let inlet = Inlet {
        queue: queue.clone(),
        channels: from as usize,
    };
    let outlet = Outlet {
        queue,
        channels: to as usize,
        ratio: input_hz as f64 / output_hz as f64,
        phase: 0.0,
        current: None,
        next: None,
        cushion: output_hz as usize / 50,
        delay: 0,
        target: input_hz as f64 * 0.030,
        skew: 0.0,
        gain: 0.0,
        ramp: 1.0 / (output_hz as f32 * 0.005),
    };
    (inlet, outlet)
}

impl Inlet {
    pub fn push(&self, samples: &[f32]) {
        for frame in samples.chunks_exact(self.channels) {
            let clean = |s: f32| if s.is_finite() { s } else { 0.0 };
            let left = clean(frame[0]);
            let right = clean(*frame.get(1).unwrap_or(&left));
            // If playback stalls, keep live audio instead of building up delay.
            self.queue.force_push([left, right]);
        }
    }
}

impl Outlet {
    pub fn render(&mut self, data: &mut [f32], percent: u32) {
        data.fill(0.0);
        let level = percent.min(100) as f32 / 100.0;
        // Slowly correct steady clock drift; ignore small variations in callback timing.
        let error = self.queue.len() as f64 / self.target - 1.0;
        self.skew += (error - self.skew) * 0.02;
        let correction = self.skew.signum() * (self.skew.abs() - 0.20).clamp(0.0, 1.0);
        let step = self.ratio * (1.0 + correction * 0.002);
        for frame in data.chunks_exact_mut(self.channels) {
            if self.current.is_none() {
                self.current = self.queue.pop();
                if self.current.is_none() {
                    self.skew = 0.0;
                    break;
                }
                // Delay by time, not by the arrival of more packets. This also
                // plays brief notifications followed by an idle loopback stream.
                self.delay = self.cushion;
                self.phase = 0.0;
            }
            if self.delay > 0 {
                self.delay -= 1;
                continue;
            }
            let a = self.current.unwrap();
            if self.next.is_none() {
                self.next = self.queue.pop();
            }
            let b = self.next.unwrap_or(a);
            self.gain += (level - self.gain).clamp(-self.ramp, self.ramp);
            let sample = |i: usize| {
                let x = a[i] + (b[i] - a[i]) * self.phase as f32;
                (x * self.gain).clamp(-1.0, 1.0)
            };
            if self.channels == 1 {
                frame[0] = (sample(0) + sample(1)) * 0.5;
            } else {
                frame[0] = sample(0);
                frame[1] = sample(1);
            }
            self.phase += step;
            while self.phase >= 1.0 {
                self.phase -= 1.0;
                self.current = self.next.take().or_else(|| self.queue.pop());
                if self.current.is_none() {
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_stereo_and_adjusts_only_the_copy() {
        let (input, mut out) = bridge(48000, 2, 48000, 2);
        let source = [0.8, -0.4].repeat(4000);
        input.push(&source);
        let mut data = vec![0.0; 3200];
        out.render(&mut data, 50);
        assert_eq!(&data[3198..], &[0.4, -0.2]);
        out.render(&mut data, 100);
        assert_eq!(&data[3198..], &[0.8, -0.4]);
        assert_eq!(&source[..2], &[0.8, -0.4]);
        out.render(&mut data, 0);
        assert_eq!(&data[3198..], &[0.0, 0.0]);
    }

    #[test]
    fn short_clip_survives_idle_and_never_repeats() {
        let (input, mut out) = bridge(48000, 1, 48000, 2);
        input.push(&[0.25; 480]);
        let mut data = vec![1.; 4800];
        out.render(&mut data, 100);
        assert!(data[..1920].iter().all(|v| *v == 0.));
        assert_eq!(&data[2600..2602], &[0.25, 0.25]);
        assert!(data[2880..].iter().all(|v| *v == 0.));
        out.render(&mut data, 100);
        assert!(data.iter().all(|v| *v == 0.));
    }

    #[test]
    fn rates_and_drifting_clocks_stay_bounded() {
        for (from, to) in [(44100, 48000), (48000, 44100)] {
            for drift in [-1, 1] {
                let (input, mut out) = bridge(from, 2, to, 2);
                let mut data = vec![0.; to as usize / 50];
                let samples = vec![0.4; from as usize / 50];
                for i in 0..6000 {
                    if i % 5 == 0 && drift < 0 {
                        input.push(&samples[2..]);
                    } else {
                        input.push(&samples);
                        if i % 5 == 0 {
                            input.push(&samples[..2]);
                        }
                    }
                    out.render(&mut data, 100);
                    if i > 3 {
                        assert!(data.iter().all(|v| (*v - 0.4).abs() < 0.0001));
                    }
                    assert!(out.queue.len() < from as usize / 16);
                }
            }
        }
    }

    #[test]
    fn overrun_discards_old_frames_and_sanitizes_bad_samples() {
        let (input, mut out) = bridge(48000, 2, 48000, 1);
        input.push(&[0.9; 12000]);
        input.push(&[f32::NAN, 0.5].repeat(6000));
        assert_eq!(out.queue.len(), 5760);
        let mut data = vec![1.; 2000];
        out.render(&mut data, 100);
        assert_eq!(data[1999], 0.25);
    }
}
