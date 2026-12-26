//! Cross-platform time helpers.
//!
//! wasm32-unknown-unknown does not support std::time::Instant::now() or
//! std::time::SystemTime::now(). Use this module anywhere runtime code needs
//! wall-clock or monotonic time.

pub use std::time::Duration;

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub use web_time::Instant;

#[cfg(all(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    not(feature = "virtual-clock")
))]
pub use std::time::Instant;

#[cfg(feature = "virtual-clock")]
pub use virtual_clock::{Instant, ScopedVirtualClock, advance_virtual_clock};

/// A monotonic clock that only moves when told to, with the parts of
/// `std::time::Instant`'s API the engine uses: VM replays then run the same
/// on every machine and at any speed.
#[cfg(feature = "virtual-clock")]
mod virtual_clock {
    use std::cell::RefCell;
    use std::ops::{Add, AddAssign, Sub, SubAssign};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    /// Nanoseconds since the virtual epoch; starts at one day so that
    /// subtracting small durations from `now()` stays valid.
    const EPOCH_NS: u64 = 86_400_000_000_000;
    // Keep the existing process clock for standalone replays and callers
    // that have not selected an embedded VM clock.
    static NOW_NS: AtomicU64 = AtomicU64::new(EPOCH_NS);

    thread_local! {
        static ACTIVE_CLOCK: RefCell<Option<Arc<AtomicU64>>> = const { RefCell::new(None) };
    }

    /// One embedded VM's existing virtual clock, selected only for an owned
    /// synchronous runtime call. No audio/device or wall-clock time uses it.
    #[derive(Clone, Debug)]
    pub struct ScopedVirtualClock(Arc<AtomicU64>);

    impl Default for ScopedVirtualClock {
        fn default() -> Self {
            Self(Arc::new(AtomicU64::new(EPOCH_NS)))
        }
    }

    impl ScopedVirtualClock {
        /// Nest safely across host callbacks, and restore the prior clock
        /// on normal return or unwinding. Unscoped callers remain unchanged.
        pub fn with_scope<R>(&self, f: impl FnOnce() -> R) -> R {
            struct Restore(Option<Arc<AtomicU64>>);
            impl Drop for Restore {
                fn drop(&mut self) {
                    ACTIVE_CLOCK.with(|active| {
                        active.replace(self.0.take());
                    });
                }
            }
            let previous = ACTIVE_CLOCK.with(|active| active.replace(Some(Arc::clone(&self.0))));
            let _restore = Restore(previous);
            f()
        }
    }

    fn with_now<R>(f: impl FnOnce(&AtomicU64) -> R) -> R {
        ACTIVE_CLOCK.with(|active| {
            let active = active.borrow();
            f(active.as_deref().unwrap_or(&NOW_NS))
        })
    }

    pub fn advance_virtual_clock(by: Duration) {
        with_now(|now| now.fetch_add(by.as_nanos() as u64, Ordering::SeqCst));
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
    pub struct Instant(u64);

    impl Instant {
        pub fn now() -> Self {
            Self(with_now(|now| now.load(Ordering::SeqCst)))
        }

        pub fn elapsed(&self) -> Duration {
            Self::now().saturating_duration_since(*self)
        }

        pub fn duration_since(&self, earlier: Self) -> Duration {
            self.saturating_duration_since(earlier)
        }

        pub fn saturating_duration_since(&self, earlier: Self) -> Duration {
            Duration::from_nanos(self.0.saturating_sub(earlier.0))
        }

        pub fn checked_duration_since(&self, earlier: Self) -> Option<Duration> {
            self.0.checked_sub(earlier.0).map(Duration::from_nanos)
        }

        pub fn checked_add(&self, d: Duration) -> Option<Self> {
            self.0.checked_add(d.as_nanos() as u64).map(Self)
        }

        pub fn checked_sub(&self, d: Duration) -> Option<Self> {
            self.0.checked_sub(d.as_nanos() as u64).map(Self)
        }
    }

    impl Add<Duration> for Instant {
        type Output = Self;
        fn add(self, d: Duration) -> Self {
            self.checked_add(d).expect("virtual instant overflow")
        }
    }

    impl AddAssign<Duration> for Instant {
        fn add_assign(&mut self, d: Duration) {
            *self = *self + d;
        }
    }

    impl Sub<Duration> for Instant {
        type Output = Self;
        fn sub(self, d: Duration) -> Self {
            self.checked_sub(d).expect("virtual instant underflow")
        }
    }

    impl SubAssign<Duration> for Instant {
        fn sub_assign(&mut self, d: Duration) {
            *self = *self - d;
        }
    }

    impl Sub<Instant> for Instant {
        type Output = Duration;
        fn sub(self, other: Instant) -> Duration {
            self.saturating_duration_since(other)
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn scoped_virtual_clock_nested_and_unwind_restore() {
            let a = ScopedVirtualClock::default();
            let b = ScopedVirtualClock::default();
            // The process clock may be used by other parallel unit tests.
            // Check identity, not a concurrent global timestamp.
            assert!(with_now(|now| std::ptr::eq(now, &NOW_NS)));
            a.with_scope(|| {
                let start = Instant::now();
                advance_virtual_clock(Duration::from_millis(16));
                b.with_scope(|| {
                    assert_eq!(Instant::now().0, EPOCH_NS);
                    advance_virtual_clock(Duration::from_millis(48));
                });
                assert_eq!(start.elapsed(), Duration::from_millis(16));
                let result = std::panic::catch_unwind(|| {
                    b.with_scope(|| {
                        advance_virtual_clock(Duration::from_millis(2));
                        panic!("synthetic scoped unwind");
                    });
                });
                assert!(result.is_err());
                assert_eq!(start.elapsed(), Duration::from_millis(16));
                a.with_scope(|| advance_virtual_clock(Duration::from_millis(1)));
                assert_eq!(start.elapsed(), Duration::from_millis(17));
            });
            assert!(with_now(|now| std::ptr::eq(now, &NOW_NS)));
            a.with_scope(|| assert_eq!(Instant::now().0, EPOCH_NS + 17_000_000));
            b.with_scope(|| assert_eq!(Instant::now().0, EPOCH_NS + 50_000_000));
        }

        #[test]
        fn scoped_virtual_clock_does_not_leak_to_other_threads() {
            let a = ScopedVirtualClock::default();
            a.with_scope(|| {
                advance_virtual_clock(Duration::from_millis(31));
                std::thread::scope(|s| {
                    s.spawn(|| {
                        assert!(with_now(|now| std::ptr::eq(now, &NOW_NS)));
                        let b = ScopedVirtualClock::default();
                        b.with_scope(|| {
                            assert_eq!(Instant::now().0, EPOCH_NS);
                            advance_virtual_clock(Duration::from_millis(99));
                        });
                        assert!(with_now(|now| std::ptr::eq(now, &NOW_NS)));
                    })
                    .join()
                    .unwrap();
                });
                assert_eq!(Instant::now().0, EPOCH_NS + 31_000_000);
            });
            assert!(with_now(|now| std::ptr::eq(now, &NOW_NS)));
        }
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub fn unix_time_millis() -> u128 {
    let ms = js_sys::Date::now();
    if ms.is_finite() && ms > 0.0 {
        ms as u128
    } else {
        0
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub fn unix_time_millis() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

pub fn unix_time_secs() -> u64 {
    (unix_time_millis() / 1000) as u64
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LocalTimeFields {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    /// 0 = Sunday, 6 = Saturday, matching Windows SYSTEMTIME.wDayOfWeek.
    pub weekday_sunday0: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    pub millisecond: u32,
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub fn local_time_fields() -> LocalTimeFields {
    let now = js_sys::Date::new_0();
    LocalTimeFields {
        year: now.get_full_year() as i32,
        month: now.get_month() + 1,
        day: now.get_date(),
        weekday_sunday0: now.get_day(),
        hour: now.get_hours(),
        minute: now.get_minutes(),
        second: now.get_seconds(),
        millisecond: now.get_milliseconds(),
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub fn local_time_fields() -> LocalTimeFields {
    use chrono::{Datelike, Timelike};

    let now = chrono::Local::now();
    LocalTimeFields {
        year: now.year(),
        month: now.month(),
        day: now.day(),
        weekday_sunday0: now.weekday().num_days_from_sunday(),
        hour: now.hour(),
        minute: now.minute(),
        second: now.second(),
        millisecond: now.timestamp_subsec_millis(),
    }
}

pub fn local_log_timestamp() -> String {
    let t = local_time_fields();
    format!(
        "[{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}]",
        year = t.year,
        month = t.month,
        day = t.day,
        hour = t.hour,
        minute = t.minute,
        second = t.second,
    )
}
