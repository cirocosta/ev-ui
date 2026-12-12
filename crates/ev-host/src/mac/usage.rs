//! Process resource use, for perf cases and the demo. It lives here
//! because it needs a system call and the rest of the crate forbids unsafe.

use std::mem::MaybeUninit;
use std::time::Duration;

/// CPU time and peak memory of this process so far.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessUsage {
    /// User plus system CPU time.
    pub cpu: Duration,
    /// Peak resident set size in bytes.
    pub peak_rss: u64,
}

/// Reads this process's usage, or `None` if the system refuses.
pub fn process_usage() -> Option<ProcessUsage> {
    let mut usage = MaybeUninit::<libc::rusage>::zeroed();
    // SAFETY: `usage` is a valid, writable `rusage` and `RUSAGE_SELF` is a
    // valid selector; the call only writes through the pointer.
    let status = unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) };
    if status != 0 {
        return None;
    }
    // SAFETY: a zero status means the kernel filled the whole struct, and
    // the zeroed start makes every field valid regardless.
    let usage = unsafe { usage.assume_init() };
    let span = |t: libc::timeval| {
        Duration::from_secs(u64::try_from(t.tv_sec).unwrap_or(0))
            + Duration::from_micros(u64::try_from(t.tv_usec).unwrap_or(0))
    };
    Some(ProcessUsage {
        cpu: span(usage.ru_utime) + span(usage.ru_stime),
        // macOS reports ru_maxrss in bytes.
        peak_rss: u64::try_from(usage.ru_maxrss).unwrap_or(0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_grows_with_work() {
        let before = process_usage().expect("getrusage works");
        let mut x = 0_u64;
        for i in 0..200_000_000_u64 {
            x = x.wrapping_add(std::hint::black_box(i));
        }
        std::hint::black_box(x);
        let after = process_usage().expect("getrusage works");
        assert!(after.cpu > before.cpu);
        assert!(after.peak_rss > 0);
    }
}
