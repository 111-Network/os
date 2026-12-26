//! The two clocks nobody sets. The wall clock is whatever answered the node's NTP last.

use std::time::Duration;

/// `CLOCK_BOOTTIME`: since this boot, a sleeping machine's time too.
pub fn since_boot() -> Option<Duration> {
    read(libc::CLOCK_BOOTTIME)
}

/// `CLOCK_MONOTONIC`: since this boot, without the time asleep.
pub fn awake() -> Option<Duration> {
    read(libc::CLOCK_MONOTONIC)
}

fn read(clock: libc::clockid_t) -> Option<Duration> {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid, writable timespec, and both callers name a clock Linux has.
    if unsafe { libc::clock_gettime(clock, &mut ts) } != 0 {
        return None;
    }
    Some(Duration::new(
        u64::try_from(ts.tv_sec).ok()?,
        u32::try_from(ts.tv_nsec).ok()?,
    ))
}
