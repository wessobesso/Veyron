//! Locking for state shared between the event loop and worker threads.
//!
//! `std::sync::Mutex` is not reentrant: a thread that locks the same mutex
//! twice waits for itself forever. On the event loop that freezes every window
//! without any message. This guard reports the two places instead.

use std::cell::RefCell;
use std::ops::{Deref, DerefMut};
use std::panic::Location;
use std::sync::{Mutex, MutexGuard};

thread_local! {
    /// Mutexes held by this thread, by address, with the place that locked them.
    static HELD: RefCell<Vec<(usize, &'static Location<'static>)>> =
        const { RefCell::new(Vec::new()) };
}

pub struct StateGuard<'a, T> {
    guard: MutexGuard<'a, T>,
    key: usize,
}

/// Lock shared UI state.
///
/// # Panics
///
/// Panics when this thread already holds the same lock. A guard created inside
/// an expression lives until the end of the whole statement, including the
/// body of a `match` or `if let` on it.
#[track_caller]
pub fn lock<T>(mutex: &Mutex<T>) -> StateGuard<'_, T> {
    let key = std::ptr::from_ref(mutex) as usize;
    let caller = Location::caller();
    let holder = HELD.with_borrow(|held| {
        held.iter()
            .find(|(address, _)| *address == key)
            .map(|(_, location)| *location)
    });
    if let Some(holder) = holder {
        panic!("deadlock: state locked at {holder} is locked again by the same thread at {caller}");
    }
    let guard = mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    HELD.with_borrow_mut(|held| held.push((key, caller)));
    StateGuard { guard, key }
}

impl<T> Deref for StateGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.guard
    }
}

impl<T> DerefMut for StateGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.guard
    }
}

impl<T> Drop for StateGuard<'_, T> {
    fn drop(&mut self) {
        HELD.with_borrow_mut(|held| held.retain(|(address, _)| *address != self.key));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_can_be_taken_again_after_release() {
        let mutex = Mutex::new(1);
        *lock(&mutex) += 1;
        assert_eq!(*lock(&mutex), 2);
    }

    #[test]
    fn different_locks_can_be_held_together() {
        let (first, second) = (Mutex::new(1), Mutex::new(2));
        assert_eq!(*lock(&first) + *lock(&second), 3);
    }

    #[test]
    fn locking_twice_on_one_thread_is_reported_instead_of_hanging() {
        let mutex = Mutex::new((1, 2));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // Both temporary guards live until the end of this statement.
            lock(&mutex).0 + lock(&mutex).1
        }));
        let message = *result.unwrap_err().downcast::<String>().unwrap();
        assert!(message.starts_with("deadlock:"), "{message}");
        assert_eq!(message.matches("state_lock.rs").count(), 2, "{message}");
        assert_eq!(lock(&mutex).0, 1, "the lock is usable afterwards");
    }
}
