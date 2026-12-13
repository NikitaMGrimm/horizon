//! The performance overlay (Horizon's Overlay setting): frames per second,
//! frame, CPU, GPU and wait times, and a graph of recent frame times.
use crate::{
    graphics::Overlay,
    hud::{HudAtlas, HudBatch, HudGlyphScratch, rgba},
};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::fmt::Write as _;
use std::time::{Duration, Instant};

const HISTORY: usize = 160;
const DIGITS: [&str; 10] = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];

thread_local! {
    static OVERLAY_GLYPH_SCRATCH: RefCell<HudGlyphScratch> = RefCell::new(HudGlyphScratch::new());
}

struct StackStr<const N: usize> {
    buf: [u8; N],
    len: usize,
}
impl<const N: usize> StackStr<N> {
    #[inline]
    fn new() -> Self {
        Self {
            buf: [0; N],
            len: 0,
        }
    }
    #[inline]
    fn as_str(&self) -> &str {
        std::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }
}
impl<const N: usize> std::fmt::Write for StackStr<N> {
    #[inline]
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let bytes = s.as_bytes();
        let rem = N.saturating_sub(self.len);
        let take = bytes.len().min(rem);
        self.buf[self.len..self.len + take].copy_from_slice(&bytes[..take]);
        self.len += take;
        Ok(())
    }
}

/// When the last frame reached the screen, for timing the counters that describe
/// presented frames. A redraw pass that draws nothing (the swapchain gave it no
/// image) must not advance this clock, so the skipped passes fold into the next
/// presented frame's interval instead of timing that frame from the last empty
/// pass. Simulation keeps its own per-pass delta; this clock is only for the
/// frame-time/FPS counters.
#[derive(Clone, Copy, Debug)]
pub struct PresentedClock {
    last_presented: Instant,
}
impl PresentedClock {
    pub fn new(start: Instant) -> Self {
        Self {
            last_presented: start,
        }
    }
    /// Time since the last presented frame at `now`, without advancing the clock.
    pub fn elapsed_at(&self, now: Instant) -> Duration {
        now.duration_since(self.last_presented)
    }
    /// Time since the last presented frame, advancing the clock to `now`. Call
    /// only for a pass that actually presented a frame.
    pub fn presented(&mut self, now: Instant) -> Duration {
        let elapsed = self.elapsed_at(now);
        self.last_presented = now;
        elapsed
    }
}

#[derive(Default)]
pub struct FrameGraph {
    /// Frame, CPU, GPU and wait milliseconds of recent frames, oldest first.
    frames: VecDeque<(f32, f32, f32, f32)>,
    /// The resolution scale Dynamic Resolution has the world at, in percent, while it is on:
    /// the numbers above were measured at a resolution that moves.
    pub dynamic_scale: Option<u32>,
}
impl FrameGraph {
    /// One presented frame's times. `wait_ms`: the render thread blocked on the GPU or the
    /// display (acquiring, presenting, the submit thread), in the frame but in neither the
    /// CPU's time nor the GPU's. GPU timestamps arrive asynchronously, a frame or more
    /// behind the frame that submits them, so a pass with no fresh sample (`gpu_ms: None`)
    /// repeats the last known GPU time instead of reporting 0; `frame_ms` is the interval
    /// since the last presented frame, so the held value is never paired with the tiny
    /// interval of an empty pass.
    pub fn record(&mut self, frame_ms: f32, cpu_ms: f32, gpu_ms: Option<f32>, wait_ms: f32) {
        let gpu = gpu_ms.unwrap_or_else(|| self.frames.back().map_or(0.0, |f| f.2));
        if self.frames.len() == HISTORY {
            self.frames.pop_front();
        }
        self.frames.push_back((frame_ms, cpu_ms, gpu, wait_ms));
    }
    pub fn draw(&self, mode: Overlay, batch: &mut HudBatch, atlas: &HudAtlas) {
        if mode == Overlay::Off || self.frames.is_empty() {
            return;
        }
        let mut sum_frame = 0.0f32;
        let mut sum_cpu = 0.0f32;
        let mut sum_gpu = 0.0f32;
        let mut sum_wait = 0.0f32;
        let mut worst = 0.0f32;
        for &(f, c, g, w) in &self.frames {
            sum_frame += f;
            sum_cpu += c;
            sum_gpu += g;
            sum_wait += w;
            worst = worst.max(f);
        }
        let inv_n = 1.0 / self.frames.len() as f32;
        let (frame, cpu, gpu, wait) = (
            sum_frame * inv_n,
            sum_cpu * inv_n,
            sum_gpu * inv_n,
            sum_wait * inv_n,
        );
        let mut line0 = StackStr::<64>::new();
        match self.dynamic_scale {
            Some(scale) => {
                let _ = write!(line0, "{:.0} fps  res {scale}%", 1000.0 / frame.max(0.001));
            }
            None => {
                let _ = write!(line0, "{:.0} fps", 1000.0 / frame.max(0.001));
            }
        }
        let mut line1 = StackStr::<64>::new();
        let _ = write!(line1, "frame {frame:.1} ms  max {worst:.1}");
        let lines = [line0.as_str(), line1.as_str()];
        // The times on a line of their own, each right-aligned in a slot as wide as the widest
        // two-digit time, so neither they nor the box move as they change.
        let mut cpu_s = StackStr::<16>::new();
        let mut gpu_s = StackStr::<16>::new();
        let mut wait_s = StackStr::<16>::new();
        let _ = write!(cpu_s, "{cpu:.1}");
        let _ = write!(gpu_s, "{gpu:.1}");
        let _ = write!(wait_s, "{wait:.1}");
        let times = [
            ("cpu ", cpu_s.as_str()),
            ("  gpu ", gpu_s.as_str()),
            ("  wait ", wait_s.as_str()),
        ];
        let digit = DIGITS
            .iter()
            .map(|d| atlas.font.width(d))
            .fold(0.0f32, f32::max);
        let min_slot = 3.0 * digit + atlas.font.width(".");
        let time_widths = times.map(|(label, value)| {
            let lw = atlas.font.width(label);
            let vw = atlas.font.width(value);
            (lw, vw, min_slot.max(vw))
        });
        let times_width =
            time_widths.iter().map(|&(lw, _, sw)| lw + sw).sum::<f32>() + atlas.font.width(" ms");
        let rows = lines.len() + 1;
        let width = 120.0f32.max(
            lines
                .iter()
                .map(|l| atlas.font.width(l))
                .fold(times_width, f32::max)
                + 6.0,
        );
        let x = batch.width - width - 2.0;
        let graph = if mode == Overlay::Graph { 42.0 } else { 0.0 };
        batch.fill(
            atlas,
            x,
            2.0,
            width,
            4.0 + rows as f32 * 10.0 + graph,
            rgba(0, 0, 0, 144),
        );
        OVERLAY_GLYPH_SCRATCH.with(|cell| {
            let mut scratch = cell.borrow_mut();
            for (i, &line) in lines.iter().enumerate() {
                let color = if i == 0 {
                    rgba(255, 255, 255, 255)
                } else {
                    rgba(200, 200, 200, 255)
                };
                batch.text_with_scratch(
                    atlas,
                    line,
                    x + 3.0,
                    4.0 + i as f32 * 10.0,
                    color,
                    true,
                    &mut scratch,
                );
            }
            let grey = rgba(200, 200, 200, 255);
            let y = 4.0 + lines.len() as f32 * 10.0;
            let mut tx = x + 3.0;
            for (&(label, value), &(lw, vw, sw)) in times.iter().zip(&time_widths) {
                batch.text_with_scratch(atlas, label, tx, y, grey, true, &mut scratch);
                tx += lw + sw;
                batch.text_with_scratch(atlas, value, tx - vw, y, grey, true, &mut scratch);
            }
            batch.text_with_scratch(atlas, " ms", tx, y, grey, true, &mut scratch);
        });
        if mode != Overlay::Graph {
            return;
        }
        // Bars of frame time on a 0..33 ms scale; lines at 60 and 30 fps.
        let (gy, gh) = (4.0 + rows as f32 * 10.0 + 2.0, 36.0);
        let scale = gh / 33.3;
        let bar = (width - 6.0) / HISTORY as f32;
        for (i, &(ms, cpu, _, _)) in self.frames.iter().enumerate() {
            let height = (ms * scale).min(gh);
            let bx = x + 3.0 + i as f32 * bar;
            let color = if ms > 33.3 {
                rgba(240, 90, 80, 255)
            } else if ms > 16.7 {
                rgba(240, 200, 90, 255)
            } else {
                rgba(110, 210, 120, 255)
            };
            batch.fill(atlas, bx, gy + gh - height, bar.max(1.0), height, color);
            let cpu_height = (cpu * scale).min(height);
            batch.fill(
                atlas,
                bx,
                gy + gh - cpu_height,
                bar.max(1.0),
                cpu_height,
                rgba(80, 140, 230, 200),
            );
        }
        for target in [16.7, 33.3] {
            let ly = gy + gh - target * scale;
            batch.fill(
                atlas,
                x + 3.0,
                ly,
                width - 6.0,
                1.0,
                rgba(255, 255, 255, 90),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(start: Instant, ms: u64) -> Instant {
        start + Duration::from_millis(ms)
    }

    #[test]
    fn presented_frames_without_skips_time_from_the_last_presented_frame() {
        let start = Instant::now();
        let mut clock = PresentedClock::new(start);
        assert_eq!(clock.presented(at(start, 16)), Duration::from_millis(16));
        assert_eq!(clock.presented(at(start, 32)), Duration::from_millis(16));
        assert_eq!(clock.presented(at(start, 80)), Duration::from_millis(48));
    }

    #[test]
    fn skipped_passes_fold_into_the_next_presented_frame() {
        let start = Instant::now();
        let mut clock = PresentedClock::new(start);
        assert_eq!(clock.presented(at(start, 16)), Duration::from_millis(16));
        // Empty redraw passes peek at the interval but never advance the clock.
        for ms in [20, 24, 40] {
            assert_eq!(
                clock.elapsed_at(at(start, ms)),
                Duration::from_millis(ms - 16)
            );
        }
        // The next shown frame is timed from the last shown one (32 ms), not
        // from the 40 ms empty pass (8 ms, which would read as 125 fps).
        let shown = clock.presented(at(start, 48));
        assert_eq!(shown, Duration::from_millis(32));
        assert!((1.0 / shown.as_secs_f32() - 31.25).abs() < 0.01);
    }

    #[test]
    fn the_per_pass_delta_still_covers_every_pass() {
        // The simulation delta (`Game::previous`) advances on every pass, skipped
        // or not; presented intervals partition the same wall time by shown frames.
        let start = Instant::now();
        let mut previous = start;
        let mut clock = PresentedClock::new(start);
        let mut sim_total = Duration::ZERO;
        let mut presented_total = Duration::ZERO;
        for (ms, shown) in [(16, true), (20, false), (24, false), (48, true), (64, true)] {
            let now = at(start, ms);
            sim_total += now.duration_since(previous);
            previous = now;
            if shown {
                presented_total += clock.presented(now);
            }
        }
        assert_eq!(sim_total, Duration::from_millis(64));
        assert_eq!(presented_total, Duration::from_millis(64));
    }

    #[test]
    fn a_frame_without_a_fresh_gpu_sample_keeps_the_last_gpu_time() {
        let mut graph = FrameGraph::default();
        graph.record(16.0, 5.0, None, 1.0);
        assert_eq!(graph.frames[0].2, 0.0);
        graph.record(16.0, 5.0, Some(3.6), 1.0);
        graph.record(33.0, 8.0, None, 2.0);
        // The held GPU time is paired with the presented frame's own interval.
        assert_eq!(graph.frames[2], (33.0, 8.0, 3.6, 2.0));
    }
}
