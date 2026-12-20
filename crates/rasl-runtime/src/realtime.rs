//! Thread scheduling: the show thread's real-time settings (`SCHED_FIFO`, a CPU, locked
//! memory), and the lowest priority for the editor's preview worker ([`set_idle_priority`]).
//! Each real-time setting is opt-in ([`ShowThreadOptions`]); one the process may not use is
//! logged once and skipped, and the thread runs on at normal priority.
//!
//! The only unsafe code of the runtime: libc calls, each on plain values.

use crate::show::ShowThreadOptions;

/// Apply `options` to the calling thread (and, for `lock_memory`, the process).
pub(crate) fn set_up(options: &ShowThreadOptions) {
    // A wake-up from a timed sleep is late by the thread's timer slack (50 us by default)
    set_timer_slack_ns(1);
    if let Some(cpu) = options.cpu {
        match pin_to_cpu(cpu) {
            Ok(()) => tracing::info!(cpu, "show_thread_pinned"),
            Err(error) => tracing::warn!(cpu, %error, "show_thread_not_pinned"),
        }
    }
    if let Some(priority) = options.fifo_priority {
        match set_fifo(priority) {
            Ok(()) => tracing::info!(priority, "show_thread_realtime"),
            Err(error) => tracing::warn!(priority, %error, "show_thread_not_realtime"),
        }
    }
    if options.lock_memory {
        match lock_memory() {
            Ok(()) => tracing::info!("show_memory_locked"),
            Err(error) => tracing::warn!(%error, "show_memory_not_locked"),
        }
    }
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn set_timer_slack_ns(ns: libc::c_ulong) {
    // SAFETY: prctl(PR_SET_TIMERSLACK) takes a plain integer and changes only this thread
    let _ = unsafe { libc::prctl(libc::PR_SET_TIMERSLACK, ns, 0, 0, 0) };
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn pin_to_cpu(cpu: usize) -> std::io::Result<()> {
    // SAFETY: cpu_set_t is plain data, zeroed then set through libc's own macros; the call
    // reads it and changes only this thread (pid 0)
    let result = unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        libc::CPU_SET(cpu, &mut set);
        libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &set)
    };
    if result == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn set_fifo(priority: u8) -> std::io::Result<()> {
    let param = libc::sched_param {
        sched_priority: libc::c_int::from(priority),
    };
    // SAFETY: param lives across the call, which reads it and changes only this thread
    let result =
        unsafe { libc::pthread_setschedparam(libc::pthread_self(), libc::SCHED_FIFO, &param) };
    if result == 0 {
        Ok(())
    } else {
        Err(std::io::Error::from_raw_os_error(result))
    }
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn lock_memory() -> std::io::Result<()> {
    // MCL_FUTURE locks every later allocation too: under a finite RLIMIT_MEMLOCK the
    // process's allocations start failing (and abort it) once the limit is reached, so
    // lock only when the limit is unlimited
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: getrlimit writes one rlimit through the pointer, which is valid
    if unsafe { libc::getrlimit(libc::RLIMIT_MEMLOCK, &mut limit) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    if limit.rlim_cur != libc::RLIM_INFINITY {
        return Err(std::io::Error::other(format!(
            "RLIMIT_MEMLOCK is {} bytes, not unlimited: locking every future allocation \
             would make allocations fail once it is reached (raise it with `ulimit -l unlimited` \
             or the container's memlock limit)",
            limit.rlim_cur
        )));
    }
    // SAFETY: mlockall takes flags only
    let result = unsafe { libc::mlockall(libc::MCL_CURRENT | libc::MCL_FUTURE) };
    if result == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(not(target_os = "linux"))]
fn set_timer_slack_ns(_ns: u64) {}

#[cfg(not(target_os = "linux"))]
fn pin_to_cpu(_cpu: usize) -> std::io::Result<()> {
    Err(std::io::Error::other("pinning is only built for Linux"))
}

#[cfg(not(target_os = "linux"))]
fn set_fifo(_priority: u8) -> std::io::Result<()> {
    Err(std::io::Error::other("SCHED_FIFO is only built for Linux"))
}

#[cfg(not(target_os = "linux"))]
fn lock_memory() -> std::io::Result<()> {
    Err(std::io::Error::other("mlockall is only built for Linux"))
}

/// Run the calling thread at the lowest priority the platform has (`SCHED_IDLE` on Linux),
/// so it gets a CPU only when nothing else wants one: for the editor's preview worker.
/// Changes only this thread.
///
/// # Errors
/// If the platform refuses (the caller logs it and runs on at normal priority), or has no
/// such class (not Linux).
pub fn set_idle_priority() -> std::io::Result<()> {
    set_idle()
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn set_idle() -> std::io::Result<()> {
    // SCHED_IDLE takes priority 0
    let param = libc::sched_param { sched_priority: 0 };
    // SAFETY: param lives across the call, which reads it and changes only this thread
    let result =
        unsafe { libc::pthread_setschedparam(libc::pthread_self(), libc::SCHED_IDLE, &param) };
    if result == 0 {
        Ok(())
    } else {
        Err(std::io::Error::from_raw_os_error(result))
    }
}

#[cfg(not(target_os = "linux"))]
fn set_idle() -> std::io::Result<()> {
    Err(std::io::Error::other("SCHED_IDLE is only built for Linux"))
}
