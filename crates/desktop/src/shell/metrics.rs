//! Opt-in frame-time and render-CPU telemetry for `--perf-log` / `--bench-*` runs.

const FRAME_BUDGET_60HZ_MS: f32 = 16.67;
const MAX_METRIC_SAMPLES: usize = 4096;

#[derive(Default)]
pub(super) struct AnimMetrics {
    label: &'static str,
    pub(super) active: bool,
    frame_intervals_ms: Vec<f32>,
    render_cpu_ms: Vec<f32>,
}

impl AnimMetrics {
    pub(super) fn start(&mut self, label: &'static str, log_to_stderr: bool) {
        if self.active {
            self.finish(log_to_stderr);
        }
        self.label = label;
        self.active = true;
        self.frame_intervals_ms.clear();
        self.render_cpu_ms.clear();
    }

    pub(super) fn record(&mut self, interval_ms: Option<f32>, render_ms: f32) {
        if !self.active {
            return;
        }
        if let Some(iv) = interval_ms
            && self.frame_intervals_ms.len() < MAX_METRIC_SAMPLES
        {
            self.frame_intervals_ms.push(iv);
        }
        if self.render_cpu_ms.len() < MAX_METRIC_SAMPLES {
            self.render_cpu_ms.push(render_ms);
        }
    }

    pub(super) fn finish(&mut self, log_to_stderr: bool) -> Option<String> {
        if !self.active {
            return None;
        }
        self.active = false;
        let frames = self.render_cpu_ms.len();
        if frames == 0 {
            return None;
        }
        let mut ivs = self.frame_intervals_ms.clone();
        ivs.sort_by(|a, b| a.total_cmp(b));
        let mut rcpu = self.render_cpu_ms.clone();
        rcpu.sort_by(|a, b| a.total_cmp(b));

        let avg_iv = if ivs.is_empty() {
            0.0
        } else {
            ivs.iter().sum::<f32>() / ivs.len() as f32
        };
        let p50_iv = ivs.get(ivs.len() / 2).copied().unwrap_or(0.0);
        let p95_iv = ivs
            .get(((ivs.len() as f32 * 0.95) as usize).min(ivs.len().saturating_sub(1)))
            .copied()
            .unwrap_or(0.0);
        let max_iv = ivs.last().copied().unwrap_or(0.0);
        let avg_fps = if avg_iv > 0.01 { 1000.0 / avg_iv } else { 0.0 };
        let min_fps = if max_iv > 0.01 { 1000.0 / max_iv } else { 0.0 };
        // Primary target: 60 FPS (16.67ms budget; allow +1.5ms VSync jitter).
        let dropped_60 = ivs
            .iter()
            .filter(|&&ms| ms > FRAME_BUDGET_60HZ_MS + 1.5)
            .count();
        let dropped_120 = ivs.iter().filter(|&&ms| ms > 10.0).count();
        let avg_render = rcpu.iter().sum::<f32>() / rcpu.len() as f32;
        let max_render = rcpu.last().copied().unwrap_or(0.0);

        let summary = format!(
            "[PERF {}] frames={} avg_fps={:.1} min_fps={:.1} | frame_ms(avg={:.2} p50={:.2} p95={:.2} max={:.2}) | render_cpu_ms(avg={:.2} max={:.2}) | dropped@60Hz={} dropped@120Hz={}",
            self.label,
            frames,
            avg_fps,
            min_fps,
            avg_iv,
            p50_iv,
            p95_iv,
            max_iv,
            avg_render,
            max_render,
            dropped_60,
            dropped_120
        );
        if log_to_stderr {
            eprintln!("{}", summary);
        }
        Some(summary)
    }
}
