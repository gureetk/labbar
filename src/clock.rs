use std::io;
use std::os::fd::OwnedFd;

use rustix::io::Errno;
use rustix::time::{
    ClockId, Itimerspec, TimerfdClockId, TimerfdFlags, TimerfdTimerFlags, Timespec, clock_gettime,
    timerfd_create, timerfd_settime,
};
use tokio::io::Interest;
use tokio::io::unix::AsyncFd;

/// Wakes up when the wall clock reaches the next minute.
///
/// An ordinary delay stops during suspend and does not notice when the clock is set, which would
/// leave the bar showing an old time. This timer follows the wall clock.
pub struct MinuteTimer(AsyncFd<OwnedFd>);

impl MinuteTimer {
    pub fn new() -> io::Result<Self> {
        let flags = TimerfdFlags::NONBLOCK | TimerfdFlags::CLOEXEC;
        let fd = timerfd_create(TimerfdClockId::Realtime, flags)?;
        // SAFETY: the `AsyncFd` owns `fd`, so it stays open and the same for as long as it is used.
        let fd = unsafe { AsyncFd::register_with_interest(fd, Interest::READABLE)? };
        let timer = Self(fd);
        timer.arm()?;
        Ok(timer)
    }

    /// Waits until the next minute begins or the clock is set to another time.
    pub async fn tick(&self) -> io::Result<()> {
        loop {
            let mut ready = self.0.readable().await?;
            let result = ready.try_io(|fd| {
                let mut expirations = [0; 8];
                Ok(rustix::io::read(fd, &mut expirations)?)
            });
            match result {
                Err(_would_block) => {}
                Ok(Err(err)) if err.raw_os_error() != Some(Errno::CANCELED.raw_os_error()) => {
                    return Err(err);
                }
                Ok(_) => return self.arm(),
            }
        }
    }

    fn arm(&self) -> io::Result<()> {
        // `CANCEL_ON_SET` ends the wait with `ECANCELED` when the clock is set.
        let flags = TimerfdTimerFlags::ABSTIME | TimerfdTimerFlags::CANCEL_ON_SET;
        loop {
            let now = clock_gettime(ClockId::Realtime).tv_sec;
            let next_minute = Itimerspec {
                it_interval: seconds(0),
                it_value: seconds((now / 60 + 1) * 60),
            };
            match timerfd_settime(&self.0, flags, &next_minute) {
                Ok(_) => return Ok(()),
                Err(Errno::CANCELED) => {} // Set since `now` was read, so read it again.
                Err(err) => return Err(err.into()),
            }
        }
    }
}

fn seconds(tv_sec: i64) -> Timespec {
    Timespec { tv_sec, tv_nsec: 0 }
}
