//! Waiting for files and for signals.

use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::ptr;
use std::time::Duration;

use crate::error::{Context, Result};

pub use libc::{POLLIN, POLLOUT, pollfd};

pub fn interest(fd: BorrowedFd, events: i16) -> pollfd {
    pollfd {
        fd: fd.as_raw_fd(),
        events,
        revents: 0,
    }
}

/// Return when one of these is ready, or when the time is over.
pub fn wait(mut fds: Vec<pollfd>, time: Option<Duration>) -> Result<()> {
    let time = time.map(|time| libc::timespec {
        tv_sec: time.as_secs().try_into().unwrap_or(libc::time_t::MAX),
        tv_nsec: time.subsec_nanos().into(),
    });
    let time = time.as_ref().map_or(ptr::null(), ptr::from_ref);
    // SAFETY: the list and the time outlive the call.
    let result = unsafe {
        libc::ppoll(
            fds.as_mut_ptr(),
            fds.len() as libc::nfds_t,
            time,
            ptr::null(),
        )
    };
    match io::Error::last_os_error() {
        error if result < 0 && error.kind() != io::ErrorKind::Interrupted => {
            Err(error).context("Cannot wait for events")
        }
        _ => Ok(()),
    }
}

/// The signals that ask a program to end, as a file.
pub struct Signals(OwnedFd);

impl Signals {
    /// They no longer end this program. To be called before there are threads.
    pub fn new() -> Result<Self> {
        // SAFETY: the set is only used after it has been initialised, and the
        // new file belongs to nobody else.
        unsafe {
            let mut set = std::mem::zeroed();
            libc::sigemptyset(&raw mut set);
            for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
                libc::sigaddset(&raw mut set, signal);
            }
            libc::pthread_sigmask(libc::SIG_BLOCK, &raw const set, ptr::null_mut());
            let fd: RawFd =
                libc::signalfd(-1, &raw const set, libc::SFD_CLOEXEC | libc::SFD_NONBLOCK);
            if fd < 0 {
                return Err(io::Error::last_os_error()).context("Cannot wait for signals");
            }
            Ok(Self(OwnedFd::from_raw_fd(fd)))
        }
    }

    pub fn fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }

    /// Whether one has arrived since the last call.
    pub fn arrived(&self) -> bool {
        let mut buffer = [0u8; 4 * size_of::<libc::signalfd_siginfo>()];
        // SAFETY: the buffer has this length.
        let length =
            unsafe { libc::read(self.0.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len()) };
        length > 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;
    use std::time::Instant;

    #[test]
    fn a_signal_ends_the_wait_and_is_no_failure() {
        extern "C" fn nothing(_: libc::c_int) {}
        let handler: extern "C" fn(libc::c_int) = nothing;
        // SAFETY: the handler does nothing, and this thread outlives the other
        // one.
        let waiting = unsafe {
            libc::signal(libc::SIGUSR2, handler as libc::sighandler_t);
            libc::pthread_self()
        };
        let start = Instant::now();
        thread::scope(|scope| {
            scope.spawn(move || {
                thread::sleep(Duration::from_millis(50));
                // SAFETY: see above.
                unsafe { libc::pthread_kill(waiting, libc::SIGUSR2) }
            });
            wait(Vec::new(), Some(Duration::from_secs(5))).unwrap();
        });
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn a_failure_is_not_taken_for_an_event() {
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: the limit outlives the calls, and is enough for these tests.
        unsafe {
            libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut limit);
            limit.rlim_cur = limit.rlim_cur.min(1024);
            libc::setrlimit(libc::RLIMIT_NOFILE, &raw const limit);
        }
        // Nobody can wait for more files than that.
        let nothing = pollfd {
            fd: -1,
            events: 0,
            revents: 0,
        };
        let error = wait(vec![nothing; limit.rlim_cur as usize + 1], None).unwrap_err();
        assert!(
            error.0.starts_with("Cannot wait for events: "),
            "{}",
            error.0
        );
    }
}
