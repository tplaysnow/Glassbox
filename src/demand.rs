//! Who else wants fresh data. The Network, Storage and GPU hubs only work while their tab is on screen; when an
//! AI app asks for that data, a [`Demand`] keeps the hub working for a few more seconds, whatever tab is shown.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// "Wanted until" for each of a hub's `N` pages.
pub struct Demand<const N: usize> {
    start: Instant,
    /// Milliseconds since `start`; 0 = never wanted.
    until: [AtomicU64; N],
}

impl<const N: usize> Default for Demand<N> {
    fn default() -> Self {
        Self { start: Instant::now(), until: std::array::from_fn(|_| AtomicU64::new(0)) }
    }
}

impl<const N: usize> Demand<N> {
    /// Page `i` is wanted for at least `time` from now.
    pub fn want(&self, i: usize, time: Duration) {
        let end = (self.start.elapsed() + time).as_millis() as u64;
        self.until[i].fetch_max(end, Ordering::AcqRel);
    }

    pub fn wants(&self, i: usize) -> bool {
        (self.start.elapsed().as_millis() as u64) < self.until[i].load(Ordering::Acquire)
    }

    pub fn any(&self) -> bool {
        (0..N).any(|i| self.wants(i))
    }

    /// When something wanted now stops being wanted, for a worker that sleeps until something changes.
    pub fn next_end(&self) -> Option<Instant> {
        (0..N).filter(|&i| self.wants(i)).map(|i| self.start + Duration::from_millis(self.until[i].load(Ordering::Acquire))).min()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wanted_for_a_while_and_never_shortened() {
        let d = Demand::<2>::default();
        assert!(!d.any() && d.next_end().is_none());
        d.want(1, Duration::from_secs(60));
        assert!(d.any() && d.wants(1) && !d.wants(0));
        let end = d.next_end().unwrap();
        d.want(1, Duration::from_millis(1));
        assert_eq!(d.next_end(), Some(end), "a shorter wish must not cut a longer one");
        assert!(end > Instant::now() + Duration::from_secs(50));

        let d = Demand::<1>::default();
        d.want(0, Duration::from_millis(30));
        assert!(d.wants(0));
        std::thread::sleep(Duration::from_millis(60));
        assert!(!d.any() && d.next_end().is_none());
    }
}
