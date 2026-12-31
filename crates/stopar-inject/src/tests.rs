//! The real 64-bit code, run in the test itself, against the computation in Rust.

use super::*;
use std::{
    ptr,
    sync::atomic::{AtomicBool, AtomicI64, AtomicU8, Ordering},
    thread,
    time::{Duration, Instant},
};

/// The code in memory of the test, with functions of the C library as the original ones.
struct Loaded {
    base: *mut u8,
    payload: &'static Payload,
}

// SAFETY: the memory is written only as Stopar writes it to a game, which the code is made for.
unsafe impl Sync for Loaded {}

const SECOND: i64 = 1_000_000_000;

fn clock(id: i32) -> i64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: t is a valid variable.
    unsafe { libc::clock_gettime(id, &mut t) };
    t.tv_sec * SECOND + t.tv_nsec
}

impl Loaded {
    fn new() -> Self {
        let payload = Payload::for_bits(64);
        // SAFETY: a new mapping, large enough for the image that is copied there.
        let base = unsafe {
            let all = libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC;
            let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS;
            let base = libc::mmap(ptr::null_mut(), payload.size() as usize, all, flags, -1, 0).cast::<u8>();
            assert_ne!(base.cast(), libc::MAP_FAILED);
            ptr::copy_nonoverlapping(payload.image.as_ptr(), base, payload.image.len());
            base
        };
        let loaded = Self { base, payload };
        loaded.write(at::NOW, &(libc::clock_gettime as *const () as u64).to_le_bytes());
        loaded.write(at::SLEEP, &(libc::clock_nanosleep as *const () as u64).to_le_bytes());
        loaded.write(at::ERROR, &(libc::__errno_location as *const () as u64).to_le_bytes());
        let originals = [
            (0, libc::clock_gettime as *const ()),
            (1, libc::gettimeofday as *const ()),
            (4, libc::nanosleep as *const ()),
            (5, libc::clock_nanosleep as *const ()),
            (6, libc::usleep as *const ()),
            (7, libc::sleep as *const ()),
            (8, libc::pthread_cond_timedwait as *const ()),
            (10, libc::sem_timedwait as *const ()),
            (22, libc::syscall as *const ()),
            (23, libc::timerfd_settime as *const ()),
        ];
        for (hook, function) in originals {
            loaded.write(at::ORIGINAL + hook * 8, &(function as u64).to_le_bytes());
        }
        loaded.publish(0, &[Line::SAME; LINES]);
        loaded
    }

    fn write(&self, offset: u64, bytes: &[u8]) {
        let at = self.payload.data() + offset;
        assert!(at as usize + bytes.len() <= self.payload.size() as usize);
        // SAFETY: checked to lie in the mapping; the code reads it as memory that others change.
        unsafe { bytes.iter().enumerate().for_each(|(i, b)| self.base.add(at as usize + i).write_volatile(*b)) };
    }

    fn publish(&self, number: u8, record: &Record) {
        self.write(record_at(number), &record_bytes(record));
        // SAFETY: a byte in the mapping, which the code reads at any time.
        let active = unsafe { AtomicU8::from_ptr(self.base.add(self.payload.data() as usize)) };
        active.store(number, Ordering::SeqCst);
    }

    /// A function of the code.
    fn hook(&self, number: usize) -> *const () {
        // SAFETY: the offset lies in the image.
        unsafe { self.base.add(self.payload.hook(number).unwrap() as usize).cast_const().cast() }
    }

    fn clock_gettime(&self, id: i32) -> i64 {
        let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: the hook has the signature of the original function.
        let result = unsafe {
            let call: extern "C" fn(i32, *mut libc::timespec) -> i32 = std::mem::transmute(self.hook(0));
            call(id, &mut t)
        };
        assert_eq!(result, 0);
        t.tv_sec * SECOND + t.tv_nsec
    }
}

/// Sets a speed for the clocks of the test like Stopar does.
struct Setter<'a> {
    loaded: &'a Loaded,
    number: u8,
    record: Record,
}

const LEAD: i64 = 2_000_000;

impl<'a> Setter<'a> {
    fn new(loaded: &'a Loaded) -> Self {
        Self { loaded, number: 0, record: [Line::SAME; LINES] }
    }

    fn set(&mut self, goal: Goal) {
        let now = [0, 1, 4, 7].map(clock);
        while (0..LINES).any(|i| !self.record[i].is_settled(clock([0, 1, 4, 7][i]), now[i] + LEAD)) {
            thread::sleep(Duration::from_micros(200));
        }
        let now = [0, 1, 4, 7].map(clock);
        self.record = std::array::from_fn(|i| self.record[i].then(now[i], now[i] + LEAD, goal));
        self.number = self.number.wrapping_add(1);
        self.loaded.publish(self.number, &self.record);
    }
}

fn speed(times: f64) -> Goal {
    Goal::Speed { speed: (times * f64::from(ONE)) as u32, lease: 100 * SECOND }
}

#[test]
fn the_code_has_all_hooks() {
    for (bits, wide) in [(64, false), (32, true)] {
        let payload = Payload::for_bits(bits);
        for hook in 0..HOOKS {
            let expected = hook <= 31 || wide && (32..=55).contains(&hook) && ![38, 39, 54].contains(&hook);
            assert_eq!(payload.hook(hook).is_some(), expected, "{bits} {hook}");
            assert!(payload.hook(hook).is_none_or(|at| at > 0 && at < payload.data()));
        }
        assert!(payload.size() <= 1 << 20, "more than the helper allocates");
    }
}

#[test]
fn a_line_is_continuous() {
    let mut state = 7u64;
    let mut random = |end: i64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 8) as i64 % end
    };
    for start in [0, 5 * SECOND, 1_800_000_000 * SECOND] {
        let (mut line, mut now) = (Line::SAME, start);
        for _ in 0..2000 {
            let goal = match random(4) {
                0 => Goal::Real,
                1 => Goal::Speed { speed: ONE, lease: SECOND },
                _ => Goal::Speed { speed: ONE / 10 + random(10 * i64::from(ONE)) as u32, lease: 3 * SECOND },
            };
            now += 1 + random(5 * SECOND);
            while !line.is_settled(now, now + LEAD) {
                now += LEAD;
            }
            let next = line.then(now, now + LEAD, goal);
            for t in [now, now + 1, now + LEAD / 2, now + LEAD - 1] {
                assert_eq!(line.at(t), next.at(t), "different before the change");
            }
            let mut times: Vec<i64> = [next.r1, next.r2].iter().flat_map(|at| at - 2..at + 3).chain([now]).collect();
            times.sort_unstable();
            for pair in times.windows(2) {
                let (passed, value) = (pair[1] - pair[0], next.at(pair[1]) - next.at(pair[0]));
                assert!((0..=11 * passed + 1).contains(&value), "a jump of {value} after {passed}");
            }
            if goal == Goal::Real {
                assert!((next.at(next.r2) - next.r2).abs() <= 1, "the real time was not reached");
                assert!((next.at(next.r2 + SECOND) - next.r2 - SECOND).abs() <= 1);
            }
            assert_eq!(Line::from_bytes(&next.to_bytes()), next);
            line = next;
        }
    }
}

#[test]
fn time_never_goes_back_whatever_happens() {
    let loaded = Loaded::new();
    let end = AtomicBool::new(false);
    // The latest time anybody has seen, for each clock.
    let seen = [const { AtomicI64::new(0) }; 8];
    let calls = AtomicI64::new(0);
    thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                while !end.load(Ordering::Relaxed) {
                    for id in [0, 1, 4, 5, 6, 7] {
                        let before = seen[id].load(Ordering::SeqCst);
                        let now = loaded.clock_gettime(id as i32);
                        assert!(now >= before, "clock {id} went back by {}", before - now);
                        seen[id].fetch_max(now, Ordering::SeqCst);
                    }
                    calls.fetch_add(6, Ordering::Relaxed);
                }
            });
        }
        let mut setter = Setter::new(&loaded);
        let started = Instant::now();
        let mut round = 0;
        while started.elapsed() < Duration::from_secs(3) {
            round += 1;
            let goal = [speed(0.1), speed(10.), Goal::Real, speed(0.5), speed(1.), speed(5.)][round % 6];
            setter.set(goal);
            if round % 50 == 0 {
                // Stopar was held up between reading the clock and writing: the change comes late.
                setter.record = std::array::from_fn(|i| {
                    let now = clock([0, 1, 4, 7][i]) - 20_000_000;
                    if setter.record[i].r2 < now {
                        setter.record[i].then(now, now + LEAD, goal)
                    } else {
                        setter.record[i]
                    }
                });
                setter.number = setter.number.wrapping_add(1);
                loaded.publish(setter.number, &setter.record);
            }
        }
        end.store(true, Ordering::Relaxed);
        println!("{round} changes, {} calls", calls.load(Ordering::Relaxed));
        assert!(round > 200);
    });
}

#[test]
fn the_code_computes_the_same() {
    let loaded = Loaded::new();
    let mut setter = Setter::new(&loaded);
    for goal in [speed(0.25), speed(10.), Goal::Real, speed(1.), speed(3.3)] {
        setter.set(goal);
        thread::sleep(Duration::from_millis(20));
        for (id, line) in [(0, REAL), (1, MONO), (4, RAW), (5, REAL), (6, MONO), (7, BOOT)] {
            let before = setter.record[line].at(clock(id));
            let now = loaded.clock_gettime(id);
            let after = setter.record[line].at(clock(id));
            assert!((before..=after).contains(&now), "clock {id}: {before} {now} {after}");
        }
    }
    // Time a thread has used is not time.
    assert!(loaded.clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID) < 3 * SECOND);
}

#[test]
fn a_speed_ends_with_its_lease() {
    let loaded = Loaded::new();
    let mut setter = Setter::new(&loaded);
    setter.set(Goal::Speed { speed: 5 * ONE, lease: SECOND / 5 });
    let start = (Instant::now(), loaded.clock_gettime(1));
    thread::sleep(Duration::from_millis(600));
    // 0.2 s five times faster, the rest at the real pace.
    let (real, game) = (start.0.elapsed().as_nanos() as i64, loaded.clock_gettime(1) - start.1);
    assert!((game - real - 4 * SECOND / 5).abs() < 20_000_000, "{real} {game}");
}

#[test]
fn waits_follow_the_time_of_the_game() {
    let loaded = Loaded::new();
    let mut setter = Setter::new(&loaded);
    // SAFETY: the hooks have the signatures of the original functions, and all pointers are to valid variables.
    unsafe {
        let nanosleep: extern "C" fn(*const libc::timespec, *mut libc::timespec) -> i32 =
            std::mem::transmute(loaded.hook(4));
        let clock_nanosleep: extern "C" fn(i32, i32, *const libc::timespec, *mut libc::timespec) -> i32 =
            std::mem::transmute(loaded.hook(5));
        let sem_timedwait: extern "C" fn(*mut libc::sem_t, *const libc::timespec) -> i32 =
            std::mem::transmute(loaded.hook(10));
        let cond_timedwait: extern "C" fn(
            *mut libc::pthread_cond_t,
            *mut libc::pthread_mutex_t,
            *const libc::timespec,
        ) -> i32 = std::mem::transmute(loaded.hook(8));
        let syscall: extern "C" fn(i64, *const u32, i64, i64, *const libc::timespec, usize, i64) -> i64 =
            std::mem::transmute(loaded.hook(22));
        let spec = |ns: i64| libc::timespec { tv_sec: ns / SECOND, tv_nsec: ns % SECOND };
        let mut semaphore = std::mem::zeroed();
        libc::sem_init(&mut semaphore, 0, 0);
        for times in [0.25, 1., 4., 10.] {
            // The game gets far ahead, where a wait for its time by the real clock would last long.
            setter.set(speed(times));
            thread::sleep(Duration::from_millis(5));
            let length = 100_000_000i64;
            let check = |name: &str, wait: &mut dyn FnMut()| {
                let (real, game) = (Instant::now(), loaded.clock_gettime(1));
                wait();
                let (real, game) = (real.elapsed().as_secs_f64(), loaded.clock_gettime(1) - game);
                assert!(game >= length, "{name} at {times} ended early: {game}");
                let expected = 0.1 / times;
                assert!(real < expected + 0.05, "{name} at {times} took {real} s instead of {expected}");
            };
            check("nanosleep", &mut || assert_eq!(nanosleep(&spec(length), ptr::null_mut()), 0));
            check("clock_nanosleep", &mut || {
                let until = spec(loaded.clock_gettime(1) + length);
                assert_eq!(clock_nanosleep(1, libc::TIMER_ABSTIME, &until, ptr::null_mut()), 0);
            });
            check("sem_timedwait", &mut || {
                let until = spec(loaded.clock_gettime(0) + length + 1000);
                assert_eq!(sem_timedwait(&mut semaphore, &until), -1);
                assert_eq!(*libc::__errno_location(), libc::ETIMEDOUT);
            });
            check("cond_timedwait", &mut || {
                let (mut cond, mut mutex) = (libc::PTHREAD_COND_INITIALIZER, libc::PTHREAD_MUTEX_INITIALIZER);
                libc::pthread_mutex_lock(&mut mutex);
                let until = spec(loaded.clock_gettime(0) + length + 1000);
                let mut wakes = 0;
                // It may wake up without a reason, as the standard allows.
                while cond_timedwait(&mut cond, &mut mutex, &until) != libc::ETIMEDOUT {
                    wakes += 1;
                }
                assert!(wakes <= 3, "{wakes}");
                libc::pthread_mutex_unlock(&mut mutex);
            });
            check("futex", &mut || {
                let (word, until) = (0u32, spec(loaded.clock_gettime(1) + length));
                while syscall(libc::SYS_futex, &word, libc::FUTEX_WAIT_BITSET.into(), 0, &until, 0, -1) == 0 {}
                assert_eq!(*libc::__errno_location(), libc::ETIMEDOUT);
            });
        }
        // The speed changes, or Stopar disappears, while a thread sleeps for what would be 20 s.
        setter.set(Goal::Speed { speed: ONE / 10, lease: SECOND / 2 });
        thread::sleep(Duration::from_millis(5));
        let real = Instant::now();
        nanosleep(&spec(2 * SECOND), ptr::null_mut());
        let took = real.elapsed().as_secs_f64();
        assert!((2.2..2.9).contains(&took), "{took}");
        // Something that has already happened, and numbers that are no time, are left to the original.
        libc::sem_post(&mut semaphore);
        assert_eq!(sem_timedwait(&mut semaphore, &spec(loaded.clock_gettime(0) + SECOND)), 0);
        assert_eq!(nanosleep(&libc::timespec { tv_sec: 0, tv_nsec: SECOND }, ptr::null_mut()), -1);
        assert_eq!(*libc::__errno_location(), libc::EINVAL);
    }
}

#[test]
fn an_alarm_that_is_as_good_as_never_stays_one() {
    let loaded = Loaded::new();
    let mut setter = Setter::new(&loaded);
    // SAFETY: the hook has the signature of the original function, and all pointers are to valid variables.
    unsafe {
        let settime: extern "C" fn(i32, i32, *const libc::itimerspec, *mut libc::itimerspec) -> i32 =
            std::mem::transmute(loaded.hook(23));
        let fd = libc::timerfd_create(libc::CLOCK_REALTIME, 0);
        assert!(fd >= 0);
        for times in [0.1, 10.] {
            setter.set(speed(times));
            thread::sleep(Duration::from_millis(5));
            // An hour, and then up to what the largest number of nanoseconds holds.
            for years in [0i64, 9, 11, 50, 200] {
                let mut spec: libc::itimerspec = std::mem::zeroed();
                let wanted = years * 31_536_000 + 3600;
                spec.it_value.tv_sec = loaded.clock_gettime(0) / SECOND + wanted;
                assert_eq!(settime(fd, libc::TIMER_ABSTIME, &spec, ptr::null_mut()), 0);
                libc::timerfd_gettime(fd, &mut spec);
                let left = spec.it_value.tv_sec as f64;
                let expected = if years > 10 { wanted as f64 } else { wanted as f64 / times };
                assert!((left / expected - 1.).abs() < 0.05, "{years} years at {times}: {left} instead of {expected}");
            }
        }
        libc::close(fd);
    }
}

#[test]
fn the_system_gets_the_real_time() {
    let loaded = Loaded::new();
    Setter::new(&loaded).set(speed(10.));
    thread::sleep(Duration::from_millis(50));
    assert!(loaded.clock_gettime(1) - clock(1) > SECOND / 5);
    // As if this test were a driver, among others.
    let own = Loaded::clock_gettime as *const () as u64 & !0xf_ffff;
    let (offset, bytes) = list_at(1, &[(0x1000, 0x2000), (own, own + 0x20_0000), (own + 0x40_0000, u64::MAX)]);
    loaded.write(offset, &bytes);
    loaded.write(at::ACTIVE_LIST, &[1]);
    let before = clock(1);
    assert!((before..before + SECOND / 100).contains(&loaded.clock_gettime(1)));
}

/// Two threads that cancel others for the first time at the same moment: neither goes on before the tables are there.
#[test]
fn nobody_is_cancelled_before_the_tables_are_registered() {
    static REGISTERED: AtomicBool = AtomicBool::new(false);
    static OPENED: AtomicU8 = AtomicU8::new(0);
    static EARLY: AtomicU8 = AtomicU8::new(0);
    static CANCELLED: AtomicU8 = AtomicU8::new(0);
    extern "C" fn open(_: *const u8, _: i32) -> usize {
        OPENED.fetch_add(1, Ordering::SeqCst);
        thread::sleep(Duration::from_millis(200));
        1
    }
    extern "C" fn find(_: usize, _: *const u8) -> extern "C" fn(*const u8) {
        extern "C" fn add(frames: *const u8) {
            assert!(!frames.is_null());
            REGISTERED.store(true, Ordering::SeqCst);
        }
        add
    }
    extern "C" fn cancel(_: usize) -> i32 {
        EARLY.fetch_add(u8::from(!REGISTERED.load(Ordering::SeqCst)), Ordering::SeqCst);
        CANCELLED.fetch_add(1, Ordering::SeqCst);
        0
    }
    let loaded = Loaded::new();
    loaded.write(at::OPEN, &(open as *const () as u64).to_le_bytes());
    loaded.write(at::FIND, &(find as *const () as u64).to_le_bytes());
    loaded.write(at::ORIGINAL + 31 * 8, &(cancel as *const () as u64).to_le_bytes());
    // SAFETY: the hook has the signature of the original function.
    let hook: extern "C" fn(usize) -> i32 = unsafe { std::mem::transmute(loaded.hook(31)) };
    thread::scope(|scope| {
        for i in 0..4 {
            scope.spawn(move || {
                thread::sleep(Duration::from_millis(i * 20));
                assert_eq!(hook(0), 0);
            });
        }
    });
    let counts = [&OPENED, &EARLY, &CANCELLED].map(|n| n.load(Ordering::SeqCst));
    assert_eq!(counts, [1, 0, 4]);
    // Later ones do not wait for the whole second that they would if it were never said to be done.
    let begin = Instant::now();
    assert_eq!(hook(0), 0);
    assert!(begin.elapsed() < Duration::from_millis(900));
}

#[test]
fn asking_for_the_time_stays_cheap() {
    let loaded = Loaded::new();
    Setter::new(&loaded).set(speed(2.));
    let time = |ask: &dyn Fn()| {
        let start = Instant::now();
        (0..200_000).for_each(|_| ask());
        start.elapsed().as_nanos() / 200_000
    };
    let (real, game) = (time(&|| _ = clock(1)), time(&|| _ = loaded.clock_gettime(1)));
    println!("clock_gettime: {real} ns, with the hook {game} ns");
    assert!(game < real + 1000);
}
