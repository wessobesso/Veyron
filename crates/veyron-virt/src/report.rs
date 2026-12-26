//! What libvirt prints to the terminal.
//!
//! libvirt prints every error when it occurs, before the caller can decide
//! whether it matters. Questions with a known answer should not be asked at
//! all. For lookups where "not found" is an ordinary answer, [`if_absent`]
//! keeps that answer quiet. Everything else is printed as before.

use std::cell::Cell;
use std::os::raw::c_void;
use std::sync::Once;

use virt::sys;

const ABSENT: [sys::virErrorNumber; 5] = [
    sys::VIR_ERR_NO_DOMAIN,
    sys::VIR_ERR_NO_DOMAIN_SNAPSHOT,
    sys::VIR_ERR_NO_NETWORK,
    sys::VIR_ERR_NO_STORAGE_POOL,
    sys::VIR_ERR_NO_STORAGE_VOL,
];

thread_local! {
    static ABSENCE_IS_FINE: Cell<bool> = const { Cell::new(false) };
    static QUIET: Cell<bool> = const { Cell::new(false) };
    #[cfg(test)]
    static PRINTED: Cell<usize> = const { Cell::new(0) };
}

/// Run a lookup that may find nothing. Other errors are still printed. libvirt
/// reports on the calling thread, so other threads are not affected.
pub fn if_absent<T>(lookup: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            ABSENCE_IS_FINE.set(self.0);
        }
    }
    install();
    let _restore = Restore(ABSENCE_IS_FINE.replace(true));
    lookup()
}

/// Ask whether a connection still works. A broken one is an ordinary answer.
pub fn quietly<T>(question: impl FnOnce() -> T) -> T {
    install();
    let before = QUIET.replace(true);
    let answer = question();
    QUIET.set(before);
    answer
}

fn install() {
    static INSTALLED: Once = Once::new();
    // SAFETY: the handler is a function without any data of its own.
    INSTALLED.call_once(|| unsafe { sys::virSetErrorFunc(std::ptr::null_mut(), Some(handle)) });
}

unsafe extern "C" fn handle(_data: *mut c_void, error: sys::virErrorPtr) {
    // SAFETY: libvirt passes an error that is valid during this call, or null.
    let code = unsafe { error.as_ref() }.map(|error| error.code as sys::virErrorNumber);
    if ABSENCE_IS_FINE.get() && code.is_some_and(|code| ABSENT.contains(&code)) {
        return;
    }
    if QUIET.get() {
        return;
    }
    #[cfg(test)]
    PRINTED.set(PRINTED.get() + 1);
    // SAFETY: as above. This is what libvirt does without a handler.
    unsafe { sys::virDefaultErrorFunc(error) };
}

/// The errors that `work` makes libvirt print on this thread.
#[cfg(test)]
pub fn printed(work: impl FnOnce()) -> usize {
    install();
    let before = PRINTED.get();
    work();
    PRINTED.get() - before
}

/// libvirt's own simulation. It runs in this process and has one imaginary
/// running machine. No hypervisor is involved.
#[cfg(test)]
pub fn simulated() -> (virt::connect::Connect, virt::domain::Domain) {
    let conn = virt::connect::Connect::open(Some("test:///default")).unwrap();
    let domain = conn.lookup_domain_by_name("test").unwrap();
    (conn, domain)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_expected_absence_is_quiet() {
        let (conn, _) = simulated();
        let lookup = || conn.lookup_domain_by_name("missing").is_ok();
        assert_eq!(printed(|| assert!(!if_absent(lookup))), 0);
        // Unexpected, also after the quiet lookup.
        assert_eq!(printed(|| assert!(!lookup())), 1);
        // Another error during a quiet lookup.
        let broken = || conn.lookup_domain_by_uuid_string("not a uuid").is_ok();
        assert!(printed(|| assert!(!if_absent(broken))) > 0);
    }
}
