use std::time::Duration;

use rand::Rng;

pub const DEFAULT_BACKOFF_BASE: Duration = Duration::from_secs(1);
pub const DEFAULT_BACKOFF_CAP: Duration = Duration::from_secs(60);

/// Reconnection delay calculator implementing Exponential Backoff with Full Jitter:
/// `delay = random(0..=min(cap, base * 2^attempt))`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FullJitterBackoff {
    base: Duration,
    cap: Duration,
}

impl Default for FullJitterBackoff {
    fn default() -> Self {
        Self::new(DEFAULT_BACKOFF_BASE, DEFAULT_BACKOFF_CAP)
    }
}

impl FullJitterBackoff {
    pub fn new(base: Duration, cap: Duration) -> Self {
        let effective_cap = cap.max(base);
        Self {
            base,
            cap: effective_cap,
        }
    }

    pub fn base(&self) -> Duration {
        self.base
    }

    pub fn cap(&self) -> Duration {
        self.cap
    }

    /// Computes `min(cap, base * 2^attempt)` without overflowing for large `attempt`.
    pub fn ceiling(&self, attempt: u32) -> Duration {
        let base_nanos = self.base.as_nanos();
        let cap_nanos = self.cap.as_nanos();

        if base_nanos == 0 || cap_nanos == 0 {
            return Duration::ZERO;
        }

        let shift = attempt.min(63);
        let multiplier = 1u128 << shift;
        let exp_nanos = base_nanos.saturating_mul(multiplier);
        let bounded_nanos = exp_nanos.min(cap_nanos);

        duration_from_nanos_u128(bounded_nanos)
    }

    /// Samples a delay uniformly in `0..=min(cap, base * 2^attempt)` using thread RNG.
    pub fn next_delay(&self, attempt: u32) -> Duration {
        let mut rng = rand::rng();
        self.next_delay_with_rng(attempt, &mut rng)
    }

    /// Samples a delay uniformly in `0..=min(cap, base * 2^attempt)` using a caller-supplied RNG.
    pub fn next_delay_with_rng<R: Rng + ?Sized>(&self, attempt: u32, rng: &mut R) -> Duration {
        let upper_nanos = self.ceiling(attempt).as_nanos();
        if upper_nanos == 0 {
            return Duration::ZERO;
        }

        let upper_u64 = u64::try_from(upper_nanos).unwrap_or(u64::MAX);
        let sampled_nanos = rng.random_range(0..=upper_u64);
        Duration::from_nanos(sampled_nanos)
    }
}

fn duration_from_nanos_u128(nanos: u128) -> Duration {
    let secs = u64::try_from(nanos / 1_000_000_000).unwrap_or(u64::MAX);
    let subsec_nanos = u32::try_from(nanos % 1_000_000_000).unwrap_or(999_999_999);
    Duration::new(secs, subsec_nanos)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::time::Duration;

    use super::FullJitterBackoff;

    #[test]
    fn respects_exponential_ceiling_and_cap() {
        let backoff = FullJitterBackoff::new(Duration::from_secs(1), Duration::from_secs(60));

        assert_eq!(backoff.ceiling(0), Duration::from_secs(1));
        assert_eq!(backoff.ceiling(1), Duration::from_secs(2));
        assert_eq!(backoff.ceiling(2), Duration::from_secs(4));
        assert_eq!(backoff.ceiling(5), Duration::from_secs(32));
        assert_eq!(backoff.ceiling(6), Duration::from_secs(60));
        assert_eq!(backoff.ceiling(20), Duration::from_secs(60));
        assert_eq!(backoff.ceiling(u32::MAX), Duration::from_secs(60));

        for attempt in [0, 1, 2, 3, 5, 6, 10, 64, u32::MAX] {
            let ceiling = backoff.ceiling(attempt);
            for _ in 0..50 {
                let delay = backoff.next_delay(attempt);
                assert!(
                    delay <= ceiling,
                    "delay {delay:?} exceeded ceiling {ceiling:?} for attempt {attempt}"
                );
                assert!(
                    delay <= backoff.cap(),
                    "delay {delay:?} exceeded cap {:?} for attempt {attempt}",
                    backoff.cap()
                );
            }
        }
    }

    #[test]
    fn exhibits_full_jitter_variance() {
        let backoff = FullJitterBackoff::new(Duration::from_secs(1), Duration::from_secs(60));
        let samples: Vec<Duration> = (0..200).map(|_| backoff.next_delay(5)).collect();

        let unique_values: HashSet<u128> = samples.iter().map(Duration::as_nanos).collect();
        assert!(
            unique_values.len() > 100,
            "expected high variance in full jitter samples, got only {} distinct values",
            unique_values.len()
        );

        let min_sample = samples.iter().copied().min().unwrap_or(Duration::ZERO);
        let max_sample = samples.iter().copied().max().unwrap_or(Duration::ZERO);
        assert!(
            max_sample > min_sample,
            "expected spread between min ({min_sample:?}) and max ({max_sample:?})"
        );
        assert!(
            max_sample <= Duration::from_secs(32),
            "sample {max_sample:?} exceeded attempt 5 ceiling of 32s"
        );
    }
}
