use std::process::Child;
use std::sync::Mutex;

/// Non-blocking queue of spawned child processes reaped via `try_wait()` on
/// periodic daemon ticks instead of spawning one waiter thread per child.
#[derive(Default)]
pub struct ChildReaper {
    children: Vec<Child>,
}

impl ChildReaper {
    pub const fn new() -> Self {
        Self {
            children: Vec::new(),
        }
    }

    pub fn track(&mut self, child: Child) {
        self.children.push(child);
    }

    pub fn track_many(&mut self, children: impl IntoIterator<Item = Child>) {
        self.children.extend(children);
    }

    /// Reap any exited children without blocking, retaining still-running ones.
    /// Returns the number of child entries removed in this sweep.
    pub fn reap_exited(&mut self) -> usize {
        let before = self.children.len();
        self.children.retain_mut(|child| match child.try_wait() {
            Ok(None) => true,
            Ok(Some(status)) => {
                log::debug!("Child process {} exited ({})", child.id(), status);
                false
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => true,
            Err(e) => {
                log::debug!("Child process {} try_wait failed: {}", child.id(), e);
                false
            }
        });
        before - self.children.len()
    }

    pub fn len(&self) -> usize {
        self.children.len()
    }

    pub fn is_empty(&self) -> bool {
        self.children.is_empty()
    }
}

static GLOBAL_REAPER: Mutex<ChildReaper> = Mutex::new(ChildReaper::new());

/// Enqueue a detached child process (for example from the menubar) on the
/// process-wide reaper queue so periodic daemon ticks reap it without zombies.
pub fn track(child: Child) {
    GLOBAL_REAPER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .track(child);
}

/// Reap exited children from the process-wide queue without blocking.
pub fn reap_exited() -> usize {
    GLOBAL_REAPER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .reap_exited()
}

#[cfg(test)]
#[path = "tests/child_reaper.rs"]
mod tests;
