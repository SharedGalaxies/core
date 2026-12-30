//! Limits how often something can be tried. Kept in memory, and bounded there too.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Mutex, PoisonError};

/// Counts attempts by `K` in windows of a fixed length.
pub struct Throttle<K> {
    attempts: u32,
    window_secs: u64,
    max_keys: usize,
    windows: Mutex<HashMap<K, Window>>,
}

struct Window {
    started_at: u64,
    attempts: u32,
}

impl<K: Clone + Eq + Hash> Throttle<K> {
    /// Allows `attempts` in `window_secs` for each key, and remembers up to `max_keys` keys.
    pub fn new(attempts: u32, window_secs: u64, max_keys: usize) -> Self {
        Self {
            attempts,
            window_secs,
            max_keys,
            windows: Mutex::default(),
        }
    }

    /// Counts one attempt, or says in how many seconds the next one is allowed.
    pub fn attempt(&self, key: K, now: u64) -> Result<(), u64> {
        let mut windows = self.windows.lock().unwrap_or_else(PoisonError::into_inner);
        // The difference goes both ways, so a clock that is set back locks nobody out for longer.
        let is_over = |window: &Window| window.started_at.abs_diff(now) >= self.window_secs;
        if !windows.contains_key(&key) && windows.len() >= self.max_keys {
            windows.retain(|_, window| !is_over(window));
            // Whoever fills this with keys gets the oldest forgotten, and shuts nobody else out.
            if windows.len() >= self.max_keys {
                let oldest = windows.iter().min_by_key(|(_, window)| window.started_at);
                if let Some(oldest) = oldest.map(|(key, _)| key.clone()) {
                    windows.remove(&oldest);
                }
            }
        }
        let fresh = || Window {
            started_at: now,
            attempts: 0,
        };
        let window = windows.entry(key).or_insert_with(fresh);
        if is_over(window) {
            *window = fresh();
        }
        if window.attempts >= self.attempts {
            return Err(self.window_secs - window.started_at.abs_diff(now));
        }
        window.attempts += 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attempts_are_counted_by_key_and_window() {
        let throttle = Throttle::new(2, 60, 10);
        assert_eq!(throttle.attempt("a", 100), Ok(()));
        assert_eq!(throttle.attempt("a", 130), Ok(()));
        assert_eq!(throttle.attempt("a", 130), Err(30));
        assert_eq!(throttle.attempt("a", 159), Err(1));
        assert_eq!(throttle.attempt("b", 159), Ok(()));
        // The refused ones do not make it longer.
        assert_eq!(throttle.attempt("a", 160), Ok(()));
        // A clock that was an hour ahead is no lockout.
        assert_eq!(throttle.attempt("c", 4_000), Ok(()));
        assert_eq!(throttle.attempt("c", 4_000), Ok(()));
        assert_eq!(throttle.attempt("c", 400), Ok(()));
    }

    #[test]
    fn any_number_of_keys_takes_a_bounded_amount_of_memory() {
        let throttle = Throttle::new(1, 60, 100);
        for key in 0..1_000 {
            assert_eq!(throttle.attempt(key, 100 + key / 50), Ok(()));
            assert!(throttle.windows.lock().unwrap().len() <= 100);
        }
        // The latest are still known.
        assert!(throttle.attempt(999, 119).is_err());
    }
}
