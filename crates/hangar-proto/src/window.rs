use std::sync::{Condvar, Mutex};

/// How many bytes are on their way to someone who may be slow, so that no more than a limit are.
pub struct Window {
    limit: usize,
    /// None once it is closed.
    used: Mutex<Option<usize>>,
    changed: Condvar,
}

impl Window {
    pub fn new(limit: usize) -> Self {
        Self { limit, used: Mutex::new(Some(0)), changed: Condvar::new() }
    }

    /// Waits until there is room for them. False if there won't be, as it was closed.
    pub fn take(&self, count: usize) -> bool {
        let used = self.used.lock().unwrap();
        let mut used = self.changed.wait_while(used, |used| used.is_some_and(|used| used + count > self.limit)).unwrap();
        *used = used.map(|used| used + count);
        used.is_some()
    }

    /// They have arrived.
    pub fn free(&self, count: usize) {
        let mut used = self.used.lock().unwrap();
        *used = used.map(|used| used.saturating_sub(count));
        self.changed.notify_all();
    }

    pub fn close(&self) {
        *self.used.lock().unwrap() = None;
        self.changed.notify_all();
    }
}
