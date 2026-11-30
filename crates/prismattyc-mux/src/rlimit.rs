//! Raise the soft open-file limit at process start.
//!
//! macOS launchd starts a process with a soft `RLIMIT_NOFILE` of 256. A
//! session server with many panes exhausts that and then cannot spawn the
//! next pane. The hard limit is left unchanged. The soft limit is raised to
//! 8192, or to the hard limit when that is lower, and an already higher soft
//! limit is left alone.

/// Soft limit to aim for when the hard limit does not cap us lower.
#[cfg(unix)]
const SANE_NOFILE: u64 = 8192;

/// Raise the soft open-file limit. A failure is logged and ignored: the
/// process keeps the limit it was given.
#[cfg(unix)]
pub fn raise_nofile_limit() {
    let mut limits = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `limits` is a valid `rlimit` for this process.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limits) } != 0 {
        eprintln!(
            "could not read the open-file limit: {}",
            std::io::Error::last_os_error()
        );
        return;
    }
    let desired = desired_soft(limits.rlim_cur, limits.rlim_max);
    if desired <= limits.rlim_cur {
        return;
    }
    limits.rlim_cur = desired;
    // SAFETY: `limits` is the current limit with a soft value no higher than the hard limit.
    if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limits) } != 0 {
        eprintln!(
            "could not raise the open-file limit: {}",
            std::io::Error::last_os_error()
        );
    }
}

#[cfg(unix)]
fn desired_soft(current: libc::rlim_t, hard: libc::rlim_t) -> libc::rlim_t {
    if hard == libc::RLIM_INFINITY {
        current.max(SANE_NOFILE)
    } else {
        hard.min(current.max(SANE_NOFILE))
    }
}

/// Tests that change `RLIMIT_NOFILE` take this so they do not race each other
/// or a test that spawns panes.
#[cfg(all(unix, test))]
pub(crate) fn nofile_test_lock() -> std::sync::MutexGuard<'static, ()> {
    NOFILE_TEST
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(all(unix, test))]
static NOFILE_TEST: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(all(unix, test))]
mod tests {
    use super::*;

    struct Saved(libc::rlimit);

    impl Saved {
        fn capture() -> Self {
            let mut limits = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            assert_eq!(
                unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limits) },
                0
            );
            Self(limits)
        }
    }

    impl Drop for Saved {
        fn drop(&mut self) {
            assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &self.0) }, 0);
        }
    }

    #[test]
    fn a_low_soft_limit_is_raised_up_to_the_hard_limit() {
        let _lock = nofile_test_lock();
        let saved = Saved::capture();
        let lowered = libc::rlimit {
            rlim_cur: 64.min(saved.0.rlim_max),
            rlim_max: saved.0.rlim_max,
        };
        assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &lowered) }, 0);

        raise_nofile_limit();

        let mut now = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut now) }, 0);
        if now.rlim_max != libc::RLIM_INFINITY {
            assert!(
                now.rlim_cur <= now.rlim_max,
                "soft {} exceeds hard {}",
                now.rlim_cur,
                now.rlim_max
            );
        }
        if lowered.rlim_max == libc::RLIM_INFINITY || lowered.rlim_max >= SANE_NOFILE {
            assert!(
                now.rlim_cur >= SANE_NOFILE,
                "soft limit {} stayed below {SANE_NOFILE}",
                now.rlim_cur
            );
        } else {
            assert_eq!(
                now.rlim_cur, lowered.rlim_max,
                "a hard limit below {SANE_NOFILE} is the highest soft limit"
            );
        }
        assert!(
            now.rlim_cur >= lowered.rlim_cur,
            "the soft limit was lowered"
        );
    }

    #[test]
    fn an_already_high_soft_limit_is_not_lowered() {
        assert_eq!(desired_soft(50_000, libc::RLIM_INFINITY), 50_000);
        assert_eq!(desired_soft(256, libc::RLIM_INFINITY), 8192);
        assert_eq!(desired_soft(256, 512), 512);
        assert_eq!(desired_soft(256, 16_384), 8192);
    }
}
