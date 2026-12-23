//! Counters for the Prometheus endpoint that the task rows do not give: model usage, how
//! tasks ended, how long they took and how late their events arrived. They count from the
//! start of this process; Prometheus' `rate` and `increase` handle the restarts.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use rp_core::{EventEnvelope, TaskEvent};
use rp_protocol::TaskSummary;

/// Seconds from an event's creation (on a worker in cluster mode) to the server.
const DELAY_BUCKETS: &[f64] = &[0.005, 0.01, 0.025, 0.05, 0.1, 0.2, 0.3, 0.5, 1.0, 2.5, 5.0];
/// Seconds from a task's creation to its end, queueing included.
const DURATION_BUCKETS: &[f64] = &[5.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 900.0, 1800.0];

struct Histogram {
    bounds: &'static [f64],
    /// One count per bound, not cumulative; the last one is above every bound.
    counts: Vec<AtomicU64>,
    sum_micros: AtomicU64,
}

impl Histogram {
    fn new(bounds: &'static [f64]) -> Self {
        Self {
            bounds,
            counts: (0..=bounds.len()).map(|_| AtomicU64::new(0)).collect(),
            sum_micros: AtomicU64::new(0),
        }
    }

    fn observe(&self, seconds: f64) {
        let seconds = seconds.max(0.0);
        let i = self
            .bounds
            .iter()
            .position(|b| seconds <= *b)
            .unwrap_or(self.bounds.len());
        self.counts[i].fetch_add(1, Ordering::Relaxed);
        self.sum_micros
            .fetch_add(micros(seconds), Ordering::Relaxed);
    }

    fn render(&self, out: &mut String, name: &str, help: &str) {
        let _ = writeln!(out, "# HELP {name} {help}\n# TYPE {name} histogram");
        let mut total = 0;
        for (i, count) in self.counts.iter().enumerate() {
            total += count.load(Ordering::Relaxed);
            match self.bounds.get(i) {
                Some(b) => {
                    let _ = writeln!(out, "{name}_bucket{{le=\"{b}\"}} {total}");
                }
                None => {
                    let _ = writeln!(out, "{name}_bucket{{le=\"+Inf\"}} {total}");
                }
            }
        }
        let sum = self.sum_micros.load(Ordering::Relaxed) as f64 / 1e6;
        let _ = writeln!(out, "{name}_sum {sum}\n{name}_count {total}");
    }
}

fn micros(x: f64) -> u64 {
    // Saturates; NaN becomes 0.
    (x * 1e6).round() as u64
}

pub(crate) struct Metrics {
    input_tokens: AtomicU64,
    cache_read_tokens: AtomicU64,
    cache_write_tokens: AtomicU64,
    output_tokens: AtomicU64,
    cost_micros: AtomicU64,
    /// Tasks ended, by final state.
    finished: Mutex<BTreeMap<&'static str, u64>>,
    steps: AtomicU64,
    duration: Histogram,
    event_delay: Histogram,
}

impl Metrics {
    pub fn new() -> Self {
        Self {
            input_tokens: AtomicU64::new(0),
            cache_read_tokens: AtomicU64::new(0),
            cache_write_tokens: AtomicU64::new(0),
            output_tokens: AtomicU64::new(0),
            cost_micros: AtomicU64::new(0),
            finished: Mutex::new(BTreeMap::new()),
            steps: AtomicU64::new(0),
            duration: Histogram::new(DURATION_BUCKETS),
            event_delay: Histogram::new(DELAY_BUCKETS),
        }
    }

    /// An event reaching the server for the first time.
    pub fn event(&self, env: &EventEnvelope, now_ms: u64) {
        self.event_delay
            .observe(now_ms.saturating_sub(env.ts_ms) as f64 / 1000.0);
        if let TaskEvent::LlmUsage {
            input,
            cache_read,
            cache_write,
            output,
            cost_usd,
            ..
        } = &env.event
        {
            self.input_tokens.fetch_add(*input, Ordering::Relaxed);
            self.cache_read_tokens
                .fetch_add(*cache_read, Ordering::Relaxed);
            self.cache_write_tokens
                .fetch_add(*cache_write, Ordering::Relaxed);
            self.output_tokens.fetch_add(*output, Ordering::Relaxed);
            self.cost_micros
                .fetch_add(micros(*cost_usd), Ordering::Relaxed);
        }
    }

    /// A task that has ended, as stored.
    pub fn finished(&self, task: &TaskSummary) {
        if !task.state.is_final() {
            return;
        }
        *self
            .finished
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(task.state.as_str())
            .or_default() += 1;
        self.steps
            .fetch_add(u64::from(task.steps), Ordering::Relaxed);
        if let Some(end) = task.finished_ms {
            self.duration
                .observe(end.saturating_sub(task.created_ms) as f64 / 1000.0);
        }
    }

    pub fn render(&self, out: &mut String) {
        out.push_str(
            "# HELP rustpilot_tasks_finished_total Tasks ended since the server started, by final state.\n\
             # TYPE rustpilot_tasks_finished_total counter\n",
        );
        let finished = self
            .finished
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for (state, n) in finished {
            let _ = writeln!(
                out,
                "rustpilot_tasks_finished_total{{state=\"{state}\"}} {n}"
            );
        }
        let _ = writeln!(
            out,
            "# HELP rustpilot_task_steps_total Steps of the tasks ended since the server started.\n\
             # TYPE rustpilot_task_steps_total counter\nrustpilot_task_steps_total {}",
            self.steps.load(Ordering::Relaxed)
        );
        self.duration.render(
            out,
            "rustpilot_task_duration_seconds",
            "Time from a task's creation to its end, queueing included.",
        );
        out.push_str(
            "# HELP rustpilot_llm_tokens_total Model tokens, by kind (input is the uncached part).\n\
             # TYPE rustpilot_llm_tokens_total counter\n",
        );
        for (kind, n) in [
            ("input", &self.input_tokens),
            ("cache_read", &self.cache_read_tokens),
            ("cache_write", &self.cache_write_tokens),
            ("output", &self.output_tokens),
        ] {
            let _ = writeln!(
                out,
                "rustpilot_llm_tokens_total{{kind=\"{kind}\"}} {}",
                n.load(Ordering::Relaxed)
            );
        }
        let _ = writeln!(
            out,
            "# HELP rustpilot_llm_cost_usd_total What the model calls cost, in US dollars.\n\
             # TYPE rustpilot_llm_cost_usd_total counter\nrustpilot_llm_cost_usd_total {}",
            self.cost_micros.load(Ordering::Relaxed) as f64 / 1e6
        );
        self.event_delay.render(
            out,
            "rustpilot_event_delay_seconds",
            "Time from an event's creation (on a worker in cluster mode) to the server.",
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_histogram_counts_up_to_each_bound() {
        let h = Histogram::new(&[0.1, 1.0]);
        for s in [0.05, 0.1, 0.5, 3.0] {
            h.observe(s);
        }
        let mut out = String::new();
        h.render(&mut out, "x", "test");
        assert!(out.contains("x_bucket{le=\"0.1\"} 2\n"), "{out}");
        assert!(out.contains("x_bucket{le=\"1\"} 3\n"), "{out}");
        assert!(out.contains("x_bucket{le=\"+Inf\"} 4\n"), "{out}");
        assert!(out.contains("x_sum 3.65\nx_count 4\n"), "{out}");
    }
}
