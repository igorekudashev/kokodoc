//! Going on after a mistake in the program itself.
//!
//! A panic must not cost more than the command or the page it happened in: [`guarded`] turns it into an error,
//! and the locks here can still be used afterwards. The panic hook of the program describes the place in its
//! crash log.

use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Condvar, MutexGuard, PoisonError};

use kokodoc_mupdf::{Error, Result};

/// Message of the errors that stand for a panic.
pub const INTERNAL: &str = "internal error";

thread_local! {
    static GUARDS: Cell<usize> = const { Cell::new(0) };
}

/// Runs `f`; a panic inside becomes an error.
pub fn guarded<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    GUARDS.set(GUARDS.get() + 1);
    let result = catch_unwind(AssertUnwindSafe(f));
    GUARDS.set(GUARDS.get() - 1);
    result.unwrap_or_else(|_| Err(Error::new(INTERNAL)))
}

/// Whether this thread goes on after a panic at this place.
pub fn is_guarded() -> bool {
    GUARDS.get() > 0
}

/// A mutex that does not mind that a thread has panicked while holding it. The standard one would make every
/// other thread panic, too.
#[derive(Debug, Default)]
pub struct Mutex<T>(std::sync::Mutex<T>);

impl<T> Mutex<T> {
    pub const fn new(value: T) -> Self {
        Self(std::sync::Mutex::new(value))
    }

    pub fn lock(&self) -> MutexGuard<'_, T> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Waits until `condition` is signalled.
pub fn wait<'a, T>(condition: &Condvar, guard: MutexGuard<'a, T>) -> MutexGuard<'a, T> {
    condition.wait(guard).unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_is_an_error_and_locks_survive() {
        static LOCK: Mutex<i32> = Mutex::new(1);
        let failed: Result<()> = guarded(|| {
            assert!(is_guarded());
            let mut value = LOCK.lock();
            *value = 2;
            panic!("on purpose");
        });
        assert_eq!(failed.unwrap_err().message, INTERNAL);
        assert!(!is_guarded());
        assert_eq!(*LOCK.lock(), 2);
        assert_eq!(guarded(|| Ok(5)).unwrap(), 5);
    }
}
