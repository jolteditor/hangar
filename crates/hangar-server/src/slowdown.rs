use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::error::{Error, Result};

/// The longest wait between two attempts.
const LONGEST: Duration = Duration::from_secs(60);

/// After this long without an attempt, the ones before don't count.
const TIME_TO_FORGET: Duration = Duration::from_secs(60 * 60);

/// Makes guessing slow: each failure doubles the time until the next attempt.
#[derive(Default)]
pub struct Slowdown {
    /// How many attempts in a row have failed, and when the last one was.
    failed: Mutex<HashMap<String, (u32, Instant)>>,
}

impl Slowdown {
    /// Has to be called before each attempt. The first few in a row that fail cost nothing. The attempt counts as failed until
    /// [`Self::succeeded`], so that many at once are no way around this.
    pub fn attempt(&self, what: &str, free: u32) -> Result<()> {
        let now = Instant::now();
        let mut failed = self.failed.lock().unwrap();
        failed.retain(|_, (_, last)| now - *last < TIME_TO_FORGET);
        let (count, last) = failed.entry(what.to_owned()).or_insert((0, now));
        if *count >= free {
            let wait = Duration::from_secs(1 << (*count - free).min(6)).min(LONGEST);
            let since = now - *last;
            if since < wait {
                return Err(Error::TooMany((wait - since).as_secs() + 1));
            }
        }
        *count += 1;
        *last = now;
        Ok(())
    }

    pub fn succeeded(&self, what: &str) {
        self.failed.lock().unwrap().remove(what);
    }
}
