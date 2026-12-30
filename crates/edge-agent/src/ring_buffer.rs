use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

pub const DEFAULT_RETENTION: Duration = Duration::from_secs(600);
pub const DEFAULT_MAX_SAMPLES_PER_KEY: usize = 1_024;
pub const DEFAULT_MAX_KEYS: usize = 1_024;

#[derive(Clone, Copy, Debug)]
struct MetricSample {
    timestamp: Instant,
    value: f64,
}

/// Strictly bounded in-RAM ring buffer keyed by `metric_key` (zero TSDB).
/// Retains only a rolling time window (default 10 minutes) with hard capacity caps.
#[derive(Debug)]
pub struct RingBuffer {
    retention: Duration,
    max_samples_per_key: usize,
    max_keys: usize,
    series: HashMap<String, VecDeque<MetricSample>>,
}

impl Default for RingBuffer {
    fn default() -> Self {
        Self::new(
            DEFAULT_RETENTION,
            DEFAULT_MAX_SAMPLES_PER_KEY,
            DEFAULT_MAX_KEYS,
        )
    }
}

impl RingBuffer {
    pub fn new(retention: Duration, max_samples_per_key: usize, max_keys: usize) -> Self {
        Self {
            retention,
            max_samples_per_key: max_samples_per_key.max(1),
            max_keys: max_keys.max(1),
            series: HashMap::new(),
        }
    }

    pub fn push_sample(&mut self, metric_key: &str, value: f64, now: Instant) {
        if !value.is_finite() {
            return;
        }

        if !self.series.contains_key(metric_key) && self.series.len() >= self.max_keys {
            self.evict_empty_or_oldest_key(now);
            if self.series.len() >= self.max_keys {
                return;
            }
        }

        let retention = self.retention;
        let max_samples = self.max_samples_per_key;
        let deque = self
            .series
            .entry(metric_key.to_owned())
            .or_insert_with(|| VecDeque::with_capacity(max_samples.min(64)));

        evict_expired(deque, retention, now);
        while deque.len() >= max_samples {
            deque.pop_front();
        }
        deque.push_back(MetricSample {
            timestamp: now,
            value,
        });
    }

    pub fn get_window_samples(
        &mut self,
        metric_key: &str,
        last_seconds: u32,
        now: Instant,
    ) -> Vec<f64> {
        let Some(deque) = self.series.get_mut(metric_key) else {
            return Vec::new();
        };

        evict_expired(deque, self.retention, now);
        let window = Duration::from_secs(u64::from(last_seconds));

        deque
            .iter()
            .filter(|sample| now.saturating_duration_since(sample.timestamp) <= window)
            .map(|sample| sample.value)
            .collect()
    }

    /// Computes approximate memory saturation percentage (0..=100) across bounded capacity.
    pub fn usage_pct(&self) -> u32 {
        let total_samples: usize = self.series.values().map(VecDeque::len).sum();
        let total_capacity = self.max_keys.saturating_mul(self.max_samples_per_key);
        if total_capacity == 0 {
            return 0;
        }
        let pct = total_samples.saturating_mul(100) / total_capacity;
        u32::try_from(pct.min(100)).unwrap_or(100)
    }

    fn evict_empty_or_oldest_key(&mut self, now: Instant) {
        let retention = self.retention;
        self.series.retain(|_, deque| {
            evict_expired(deque, retention, now);
            !deque.is_empty()
        });
    }
}

fn evict_expired(deque: &mut VecDeque<MetricSample>, retention: Duration, now: Instant) {
    while let Some(front) = deque.front() {
        if now.saturating_duration_since(front.timestamp) > retention {
            deque.pop_front();
        } else {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::RingBuffer;

    #[test]
    fn enforces_retention_window_and_per_key_capacity() {
        let t0 = Instant::now();
        let mut rb = RingBuffer::new(Duration::from_secs(600), 3, 16);

        rb.push_sample("cpu", 10.0, t0);
        rb.push_sample("cpu", 20.0, t0 + Duration::from_secs(10));
        rb.push_sample("cpu", 30.0, t0 + Duration::from_secs(20));
        // Exceeding max_samples_per_key (3) evicts 10.0.
        rb.push_sample("cpu", 40.0, t0 + Duration::from_secs(30));

        assert_eq!(
            rb.get_window_samples("cpu", 60, t0 + Duration::from_secs(30)),
            vec![20.0, 30.0, 40.0]
        );
        assert_eq!(
            rb.get_window_samples("cpu", 15, t0 + Duration::from_secs(30)),
            vec![30.0, 40.0]
        );

        // Past retention (600s), all samples expire.
        assert!(rb
            .get_window_samples("cpu", 600, t0 + Duration::from_secs(700))
            .is_empty());
    }
}
