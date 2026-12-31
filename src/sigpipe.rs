//! What happens when Flaker writes to a pipe whose reader is gone.
//!
//! The default is to end quietly, like other Unix tools piped into `head`. While
//! Flaker feeds a child process, a closed pipe is the child's problem instead: the
//! write fails and Flaker goes on.

const SIGPIPE: i32 = 13;
const SIG_DFL: usize = 0;
const SIG_IGN: usize = 1;
const SIG_ERR: usize = usize::MAX;

// SAFETY: signal(2) is only ever called with SIG_DFL, SIG_IGN or a disposition it
// returned earlier, so no Rust code is installed as a signal handler.
unsafe extern "C" {
    fn signal(signum: i32, handler: usize) -> usize;
}

fn set(handler: usize) -> usize {
    // SAFETY: see the declaration; changing a disposition has no memory side effects.
    unsafe { signal(SIGPIPE, handler) }
}

/// Restore the disposition that Rust's runtime replaced with "ignore".
pub fn end_quietly() {
    set(SIG_DFL);
}

/// While alive, writing to a closed pipe is an error instead of the end of Flaker.
pub struct Ignored {
    previous: usize,
}

impl Ignored {
    pub fn new() -> Self {
        Self {
            previous: set(SIG_IGN),
        }
    }
}

impl Drop for Ignored {
    fn drop(&mut self) {
        if self.previous != SIG_ERR {
            set(self.previous);
        }
    }
}
