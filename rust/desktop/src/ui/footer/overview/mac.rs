use std::time::{Duration, Instant};

const MAX_DRIVERS: usize = 32;
const BUDGET: Duration = Duration::from_millis(100);
const MIN_INTERVAL: Duration = Duration::from_millis(250);
const MAX_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Disk {
    pub(super) read_bytes_per_second: f64,
    pub(super) write_bytes_per_second: f64,
}

#[derive(Clone, Copy, Default)]
struct Totals {
    drivers: usize,
    read: u64,
    written: u64,
}

impl Totals {
    fn add(&mut self, read: u64, written: u64) -> Option<()> {
        if self.drivers >= MAX_DRIVERS {
            return None;
        }
        *self = Self {
            drivers: self.drivers + 1,
            read: self.read.checked_add(read)?,
            written: self.written.checked_add(written)?,
        };
        Some(())
    }
}

#[derive(Default)]
pub(super) struct Sampler {
    previous: Option<(Instant, Totals)>,
}

impl Sampler {
    pub(super) fn sample(&mut self) -> Option<Disk> {
        let start = Instant::now();
        if self
            .previous
            .as_ref()
            .is_some_and(|(at, _)| start.duration_since(*at) < MIN_INTERVAL)
        {
            return None;
        }
        let totals = storage::snapshot(start);
        self.observe(start, Instant::now(), totals)
    }

    fn observe(&mut self, start: Instant, now: Instant, totals: Option<Totals>) -> Option<Disk> {
        let previous = self.previous.take();
        if now.checked_duration_since(start)? > BUDGET {
            return None;
        }
        let current = totals.filter(|t| t.drivers > 0)?;
        self.previous = Some((now, current));
        let (at, old) = previous?;
        let elapsed = now.checked_duration_since(at)?;
        if current.drivers != old.drivers || !(MIN_INTERVAL..=MAX_INTERVAL).contains(&elapsed) {
            return None;
        }
        let seconds = elapsed.as_secs_f64();
        Some(Disk {
            read_bytes_per_second: current.read.checked_sub(old.read)? as f64 / seconds,
            write_bytes_per_second: current.written.checked_sub(old.written)? as f64 / seconds,
        })
    }
}

mod storage {
    use super::{BUDGET, Instant, MAX_DRIVERS, Totals};
    use objc2_foundation::{NSString, ns_string};
    use std::{
        ffi::{c_char, c_void},
        ptr::{self, NonNull},
    };

    #[cfg(target_arch = "aarch64")]
    type MachBool = i32;
    #[cfg(not(target_arch = "aarch64"))]
    type MachBool = u32;

    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        fn IOServiceMatching(name: *const c_char) -> *mut c_void;
        fn IOServiceGetMatchingServices(
            port: u32,
            matching: *mut c_void,
            iterator: *mut u32,
        ) -> i32;
        fn IOIteratorNext(iterator: u32) -> u32;
        fn IOIteratorIsValid(iterator: u32) -> MachBool;
        fn IOObjectRelease(object: u32) -> i32;
        fn IORegistryEntryCreateCFProperty(
            entry: u32,
            key: *const c_void,
            allocator: *const c_void,
            options: u32,
        ) -> *mut c_void;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(value: *const c_void);
        fn CFGetTypeID(value: *const c_void) -> usize;
        fn CFDictionaryGetTypeID() -> usize;
        fn CFDictionaryGetValue(dictionary: *const c_void, key: *const c_void) -> *const c_void;
        fn CFNumberGetTypeID() -> usize;
        fn CFNumberIsFloatType(number: *const c_void) -> u8;
        fn CFNumberGetValue(number: *const c_void, kind: isize, value: *mut c_void) -> u8;
    }

    struct Port(u32);

    impl Drop for Port {
        fn drop(&mut self) {
            unsafe { IOObjectRelease(self.0) };
        }
    }

    struct Statistics(NonNull<c_void>);

    impl Drop for Statistics {
        fn drop(&mut self) {
            unsafe { CFRelease(self.0.as_ptr()) };
        }
    }

    impl Statistics {
        fn read(driver: &Port) -> Option<Self> {
            let key = ptr::from_ref(ns_string!("Statistics")).cast();
            let property =
                unsafe { IORegistryEntryCreateCFProperty(driver.0, key, ptr::null(), 0) };
            let stats = Self(NonNull::new(property)?);
            unsafe { CFGetTypeID(property) == CFDictionaryGetTypeID() }.then_some(stats)
        }

        fn bytes(&self, key: &NSString) -> Option<u64> {
            const SINT64: isize = 4;
            let mut bytes = 0_i64;
            unsafe {
                let number = CFDictionaryGetValue(self.0.as_ptr(), ptr::from_ref(key).cast());
                if number.is_null()
                    || CFGetTypeID(number) != CFNumberGetTypeID()
                    || CFNumberIsFloatType(number) != 0
                    || CFNumberGetValue(number, SINT64, ptr::from_mut(&mut bytes).cast()) == 0
                {
                    return None;
                }
            }
            u64::try_from(bytes).ok()
        }
    }

    pub(super) fn snapshot(start: Instant) -> Option<Totals> {
        let matching =
            NonNull::new(unsafe { IOServiceMatching(c"IOBlockStorageDriver".as_ptr()) })?;
        let mut handle = 0;
        let status = unsafe { IOServiceGetMatchingServices(0, matching.as_ptr(), &mut handle) };
        if status != 0 || handle == 0 {
            return None;
        }
        let iterator = Port(handle);
        let mut totals = Totals::default();
        for _ in 0..=MAX_DRIVERS {
            if start.elapsed() > BUDGET {
                return None;
            }
            let next = unsafe { IOIteratorNext(iterator.0) };
            if next == 0 {
                return (unsafe { IOIteratorIsValid(iterator.0) } != 0).then_some(totals);
            }
            let driver = Port(next);
            if totals.drivers >= MAX_DRIVERS || start.elapsed() > BUDGET {
                return None;
            }
            let stats = Statistics::read(&driver)?;
            totals.add(
                stats.bytes(ns_string!("Bytes (Read)"))?,
                stats.bytes(ns_string!("Bytes (Write)"))?,
            )?;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reading(read: u64, written: u64) -> Totals {
        Totals {
            drivers: 1,
            read,
            written,
        }
    }

    #[test]
    fn rates_use_elapsed_time_and_keep_measured_zeroes() {
        let mut sampler = Sampler::default();
        let first = Instant::now();
        let mut old = reading(100, 50);
        old.add(20, 30).unwrap();
        assert!(sampler.observe(first, first, Some(old)).is_none());
        let next = first + Duration::from_millis(1500);
        let mut new = reading(400, 50);
        new.add(20, 30).unwrap();
        assert_eq!(
            sampler.observe(next, next, Some(new)),
            Some(Disk {
                read_bytes_per_second: 200.,
                write_bytes_per_second: 0.,
            })
        );
    }

    #[test]
    fn missing_incomplete_and_slow_samples_clear_the_baseline() {
        let first = Instant::now();
        let next = first + Duration::from_secs(1);
        let last = next + Duration::from_secs(1);
        for (delay, data) in [
            (Duration::ZERO, None),
            (Duration::ZERO, Some(Totals::default())),
            (BUDGET + Duration::from_millis(1), Some(reading(40, 40))),
        ] {
            let mut sampler = Sampler::default();
            assert!(
                sampler
                    .observe(first, first, Some(reading(20, 20)))
                    .is_none()
            );
            assert!(sampler.observe(next, next + delay, data).is_none());
            assert!(sampler.observe(last, last, Some(reading(90, 90))).is_none());
        }
    }

    #[test]
    fn pauses_resets_and_driver_changes_do_not_report_spikes() {
        let first = Instant::now();
        let baseline = reading(100, 100);
        let mut changed = baseline;
        changed.add(4000, 6000).unwrap();
        let second = Duration::from_secs(1);
        for (elapsed, data) in [
            (Duration::ZERO, baseline),
            (MAX_INTERVAL + second, baseline),
            (second, reading(99, 200)),
            (second, reading(200, 99)),
            (second, changed),
        ] {
            let mut sampler = Sampler::default();
            assert!(sampler.observe(first, first, Some(baseline)).is_none());
            let now = first + elapsed;
            assert!(sampler.observe(now, now, Some(data)).is_none());
        }
        assert!(reading(u64::MAX, 0).add(1, 0).is_none());
        assert!(reading(0, u64::MAX).add(0, 1).is_none());
        let mut full = Totals::default();
        for _ in 0..MAX_DRIVERS {
            full.add(1, 1).unwrap();
        }
        assert!(full.add(1, 1).is_none());
    }
}
