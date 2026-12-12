//! OS counters: retired instructions of the calling thread, and the
//! load average.
#![allow(unsafe_code)]

/// `PROC_PIDTHREADCOUNTS` from xnu's `sys/proc_info.h` (macOS 13 and
/// later): per-thread counts, one record per core type. Unprivileged,
/// unlike `kpc`, and per thread, unlike `getrusage`.
#[cfg(target_os = "macos")]
const PROC_PIDTHREADCOUNTS: std::ffi::c_int = 34;
/// Room for super, performance and efficiency cores. The kernel reports
/// the full level count even when the caller supplies a shorter buffer.
#[cfg(target_os = "macos")]
const LEVELS: usize = 3;

#[cfg(target_os = "macos")]
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Level {
    instructions: u64,
    cycles: u64,
    user_time_mach: u64,
    system_time_mach: u64,
    energy_nj: u64,
}

#[cfg(target_os = "macos")]
#[repr(C)]
#[derive(Default)]
struct ThreadCounts {
    len: u16,
    reserved0: u16,
    reserved1: u32,
    levels: [Level; LEVELS],
}

/// Retired instructions of the calling thread, when the OS gives them
/// cheaply: on macOS from the kernel's per-thread counters. `None`
/// elsewhere, and when the kernel refuses.
#[cfg(target_os = "macos")]
pub fn thread_instructions() -> Option<u64> {
    let mut tid = 0u64;
    let mut counts = ThreadCounts::default();
    let size = std::ffi::c_int::try_from(std::mem::size_of::<ThreadCounts>()).ok()?;
    // SAFETY: `pthread_self` names the caller; the kernel writes at most
    // `size` bytes into `counts`, which outlives the call.
    let read = unsafe {
        libc::pthread_threadid_np(libc::pthread_self(), &raw mut tid) == 0
            && libc::proc_pidinfo(
                libc::getpid(),
                PROC_PIDTHREADCOUNTS,
                tid,
                (&raw mut counts).cast(),
                size,
            ) > 0
    };
    if !read {
        return None;
    }
    counts.instructions()
}

#[cfg(target_os = "macos")]
impl ThreadCounts {
    fn instructions(&self) -> Option<u64> {
        let levels = self.levels.get(..usize::from(self.len))?;
        Some(levels.iter().map(|l| l.instructions).sum())
    }
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn includes_all_three_cpu_levels_and_rejects_partial_counts() {
    let mut counts = ThreadCounts {
        len: 3,
        ..ThreadCounts::default()
    };
    for (level, value) in counts.levels.iter_mut().zip([11, 23, 47]) {
        level.instructions = value;
    }
    assert_eq!(counts.instructions(), Some(81));
    counts.len = 2;
    assert_eq!(counts.instructions(), Some(34));
    counts.len = u16::MAX;
    assert_eq!(counts.instructions(), None);
}

/// Retired instructions of the calling thread. Not read on this OS.
#[cfg(not(target_os = "macos"))]
pub fn thread_instructions() -> Option<u64> {
    None
}

/// The 1-minute load average, if the OS reports it.
pub(crate) fn load_average() -> Option<f64> {
    let mut load = [0f64; 1];
    // SAFETY: the buffer holds the one sample requested.
    let n = unsafe { libc::getloadavg(load.as_mut_ptr(), 1) };
    (n == 1).then_some(load[0])
}

/// CPU time consumed by the calling Linux thread, excluding time asleep
/// or descheduled. This is separate from wall-clock latency.
#[cfg(target_os = "linux")]
pub fn thread_cpu_time() -> Option<std::time::Duration> {
    let mut sample = std::mem::MaybeUninit::<libc::timespec>::uninit();
    // SAFETY: writable timespec on this stack; the kernel initializes it on success.
    if unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, sample.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: the clock query succeeded and wrote the full timespec.
    let sample = unsafe { sample.assume_init() };
    let seconds = u64::try_from(sample.tv_sec).ok()?;
    let nanos = u32::try_from(sample.tv_nsec).ok()?.min(999_999_999);
    Some(std::time::Duration::new(seconds, nanos))
}

#[cfg(all(test, target_os = "linux"))]
mod linux_tests {
    #[test]
    fn thread_cpu_clock_is_monotonic() {
        let before = super::thread_cpu_time().unwrap();
        for index in 0..10_000u32 {
            std::hint::black_box(index.wrapping_mul(13));
        }
        assert!(super::thread_cpu_time().unwrap() >= before);
    }
}
