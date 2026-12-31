/* What Stopar adds to a game to change the speed of its time.
 *
 * Each function that tells the time jumps here first. The code asks the original function and converts the
 * answer:
 *
 *     time of the game = g + (real time - r) * speed
 *
 * r and g change whenever the speed does, so that both the old and the new speed give the same time at r.
 *
 * Rules:
 *  - No locks and no waiting for another thread. A thread may be stopped or killed anywhere here and the others
 *    go on.
 *  - Nothing depends on Stopar being alive. A speed is valid only until a given time (r2); then time goes on at
 *    its real pace from where it is. While Stopar runs, it moves that time ahead.
 *  - Stopar writes a whole new record first and then a single byte that says which one is valid. The new speed
 *    begins a moment later (r1), and the record holds the old one for the time before it.
 *  - The time returned last is remembered for each clock, and nobody gets an earlier one.
 *
 * No library, no global data except `data`, and no address that has to be changed when the code is moved. */

typedef unsigned char u8;
typedef unsigned int u32;
typedef int i32;
typedef unsigned long long u64 __attribute__((aligned(8)));
typedef long long i64 __attribute__((aligned(8)));
typedef unsigned long uptr;

#ifdef __x86_64__
#define WINAPI __attribute__((ms_abi))
#else
#define WINAPI __attribute__((stdcall))
#endif
#define HOOK __attribute__((used, noinline))
#define FAST static inline __attribute__((always_inline))

enum { SHIFT = 20, ONE = 1 << SHIFT, SECOND = 1000000000 };

/* Clocks that run on their own: each has its own r and g. */
enum { REAL, MONO, RAW, BOOT, LINES };
/* In a Windows program, in units of 100 ns. */
enum { COUNTER, TICKS };

struct line {
    i64 r0, g0; /* the speed s0 before r1 */
    i64 r1, g1; /* the speed s1 from r1 to r2 */
    i64 r2, g2; /* the real pace from r2 on */
    u32 s0, s1;
    u64 unused;
};
struct record { struct line lines[LINES]; };
struct range { u64 start, end; };
struct list { u64 count; struct range ranges[255]; };
struct last { i64 value; u64 unused[7]; };

/* The same layout as in src/lib.rs. */
struct data {
    u8 active;      /* the valid record */
    u8 active_list; /* the valid list of ranges */
    u8 wide;        /* the functions in `now` and `sleep` take 64-bit seconds */
    u8 framed;      /* the tables for unwinding: 1 while they are being registered, then 2 */
    u32 owner;      /* which Stopar sets the speed */
    u64 now;        /* clock_gettime, without a hook */
    u64 sleep;      /* clock_nanosleep, without a hook */
    u64 error;      /* __errno_location */
    i64 raw;        /* the last real value of the performance counter */
    u64 pages[3];   /* jumps to the hooks, for a Stopar that comes later */
    u8 used[64];    /* which hooks the game has called */
    u64 original[64];
    u64 open;       /* dlopen */
    u64 find;       /* dlsym */
    u64 unused[6];
    struct last last[16];
    struct list lists[4];
    struct record records[256];
};
extern struct data data __attribute__((visibility("hidden")));

/* The number of each hook, the same as in src/lib.rs. */
#define HOOKS(X) \
    X(0, clock_gettime) X(1, gettimeofday) X(2, time) X(3, timespec_get) \
    X(4, nanosleep) X(5, clock_nanosleep) X(6, usleep) X(7, sleep) \
    X(8, cond_timedwait) X(9, cond_clockwait) X(10, sem_timedwait) X(11, sem_clockwait) \
    X(12, mutex_timedlock) X(13, mutex_clocklock) X(14, rwlock_timedrdlock) X(15, rwlock_timedwrlock) \
    X(16, rwlock_clockrdlock) X(17, rwlock_clockwrlock) X(18, timedjoin) X(19, clockjoin) \
    X(20, cnd_timedwait) X(21, mtx_timedlock) X(22, syscall) X(23, timerfd_settime) \
    X(24, nt_counter) X(25, tick32_nt) X(26, tick32_kernel32) X(27, tick32_kernelbase) \
    X(28, tick64_kernel32) X(29, tick64_kernelbase) X(30, nt_delay) X(31, cancel)
#define HOOKS_WIDE(X) \
    X(32, clock_gettime) X(33, gettimeofday) X(34, time) X(35, timespec_get) \
    X(36, nanosleep) X(37, clock_nanosleep) \
    X(40, cond_timedwait) X(41, cond_clockwait) X(42, sem_timedwait) X(43, sem_clockwait) \
    X(44, mutex_timedlock) X(45, mutex_clocklock) X(46, rwlock_timedrdlock) X(47, rwlock_timedwrlock) \
    X(48, rwlock_clockrdlock) X(49, rwlock_clockwrlock) X(50, timedjoin) X(51, clockjoin) \
    X(52, cnd_timedwait) X(53, mtx_timedlock) X(55, timerfd_settime)

/* ---- numbers ---- */

/* The compiler would call a library for this in 32-bit code. */
FAST u64 divide(u64 n, u32 by, u32 *rest) {
#ifdef __x86_64__
    *rest = (u32)(n % by);
    return n / by;
#else
    u32 high = (u32)(n >> 32), low = (u32)n, quotient, r;
    u32 top = high / by;
    __asm__("divl %4" : "=a"(quotient), "=d"(r) : "a"(low), "d"(high % by), "r"(by));
    *rest = r;
    return (u64)top << 32 | quotient;
#endif
}

/* d * speed. What lies before the start counts at the real pace. */
FAST i64 scaled(i64 d, u32 speed) {
    if (d < 0 || speed == ONE) return d;
    return (i64)(((u64)(u32)((u64)d >> 32) * speed << (32 - SHIFT)) + ((u64)(u32)d * speed >> SHIFT));
}

/* The real time that `d` of the game takes, rounded up. */
FAST i64 unscaled(i64 d, u32 speed) {
    u32 rest;
    u64 whole;
    if (speed == ONE || !speed) return d;
    whole = divide((u64)d, speed, &rest);
    return (i64)((whole << SHIFT) + divide(((u64)rest << SHIFT) + speed - 1, speed, &rest));
}

FAST i64 load(i64 *at) {
#ifdef __x86_64__
    return *(volatile i64 *)at;
#else
    /* The only way to read eight bytes at once with general registers. */
    return __sync_val_compare_and_swap(at, 0, 0);
#endif
}

/* ---- time ---- */

/* Time of the game for a real one, and the speed at that moment. */
FAST i64 convert(u32 which, i64 real, u32 *speed) {
    volatile struct data *d = &data;
    i64 r, g;
    u32 s;
    u8 now;
    do {
        volatile struct line *line;
        now = d->active;
        line = &d->records[now].lines[which];
        if (real < line->r1) {
            r = line->r0, g = line->g0, s = line->s0;
        } else if (real < line->r2) {
            r = line->r1, g = line->g1, s = line->s1;
        } else {
            r = line->r2, g = line->g2, s = ONE;
        }
        /* The record is written again only after 255 other ones. */
    } while (d->active != now);
    if (speed) *speed = s;
    return g + scaled(real - r, s);
}

/* The later one of `value` and what was returned last. The wall clock may be set back, so `most` limits by how
 * much the last value may be ahead; 0 means no limit. */
FAST i64 forward(i64 *last, i64 value, i64 most) {
    i64 old = load(last);
    for (;;) {
        i64 seen;
        if (value <= old && !(most && old - value > most)) return old;
        seen = __sync_val_compare_and_swap(last, old, value);
        if (seen == old) return value;
        old = seen;
    }
}

FAST i64 latest(i64 *last, i64 value, i64 most) {
    i64 old = load(last);
    return value < old && !(most && old - value > most) ? old : value;
}

FAST void use(u32 hook) {
    /* Written once, so that threads do not fight for the memory. */
    if (!data.used[hook]) *(volatile u8 *)&data.used[hook] = 1;
}

/* Whether the call comes from the C library, a driver or the sound system. They get the real time: they compare
 * it with the system, not with the game. */
FAST int is_system(void *caller) {
    u64 at = (uptr)caller;
    struct list *list = &data.lists[*(volatile u8 *)&data.active_list & 3];
    u32 low = 0, high = (u32)list->count;
    while (low < high) {
        u32 middle = (low + high) / 2;
        if (list->ranges[middle].end <= at) low = middle + 1;
        else high = middle;
    }
    return low < (u32)list->count && list->ranges[low].start <= at;
}

#define ORIGINAL(hook, type) ((type)(uptr)data.original[hook])
#define ENTER(hook, call) \
    if (is_system(__builtin_return_address(0))) return call; \
    use(hook)

/* ---- Linux ---- */

struct narrow { long sec, part; };
/* On 32-bit systems only the lower half of `part` counts for the wide one. */
struct wide { i64 sec; i32 part, unused; };

/* Values that no program means as a time are left to the original function: more than about 270 years. */
enum { MOST_SECONDS = 1 << 30 };
#define VALID(t, unit) ((t)->sec >= 0 && (u64)(t)->sec < 8ULL * MOST_SECONDS && (t)->part >= 0 && (t)->part < (unit))
#define LOAD(t) ((i64)(t)->sec * SECOND + (t)->part)
#define SMALL(t) (sizeof((t)->sec) == 4)
/* A time so far away that a slow speed would take it out of all bounds: ten years. */
#define FAR_AWAY (315360000LL * SECOND)
#define STORE(t, ns) do { \
        u32 part_; \
        (t)->sec = divide((u64)(ns), SECOND, &part_); \
        (t)->part = part_; \
    } while (0)

enum { ETIMEDOUT = 110, EINTR = 4, ABSOLUTE = 1 };

FAST i32 line_of(i32 clock) {
    if (clock == 0 || clock == 5 || clock == 8) return REAL;
    if (clock == 1 || clock == 6) return MONO;
    if (clock == 4) return RAW;
    if (clock == 7 || clock == 9) return BOOT;
    return -1;
}
/* The wall clock may be set back by up to this much before the game sees it. */
FAST i64 most(i32 line) { return line == REAL ? SECOND : 0; }

static i64 real_now(i32 clock) {
    if (data.wide) {
        struct wide t = {0, 0, 0};
        ((i32(*)(i32, struct wide *))(uptr)data.now)(clock, &t);
        return LOAD(&t);
    } else {
        struct narrow t = {0, 0};
        ((i32(*)(i32, struct narrow *))(uptr)data.now)(clock, &t);
        return LOAD(&t);
    }
}

static i32 real_sleep_until(i32 clock, i64 until) {
    if (data.wide) {
        struct wide t = {0, 0, 0};
        STORE(&t, until);
        return ((i32(*)(i32, i32, struct wide *, void *))(uptr)data.sleep)(clock, ABSOLUTE, &t, 0);
    } else {
        struct narrow t;
        STORE(&t, until);
        return ((i32(*)(i32, i32, struct narrow *, void *))(uptr)data.sleep)(clock, ABSOLUTE, &t, 0);
    }
}

FAST i32 *error(void) { return ((i32 * (*)(void))(uptr)data.error)(); }

/* The speed may change during a wait, or Stopar may disappear. So a long wait is made of short ones, and after
 * each of them the time that is left is computed again. */
enum { STEP = SECOND / 4 };

struct moment { i64 real, game; u32 speed; };

FAST struct moment moment(i32 clock, i32 line) {
    struct moment m;
    m.real = real_now(clock);
    m.game = latest(&data.last[clock & 15].value, convert(line, m.real, &m.speed), most(line));
    return m;
}

/* The real time until which to wait now for `until` of the game. */
FAST i64 next_step(const struct moment *m, i64 until) {
    i64 left = until - m->game;
    if (left <= 0) return m->real;
    if (left >= scaled(STEP, m->speed)) return m->real + STEP;
    return m->real + unscaled(left, m->speed);
}

/* Sleeps until a time of the game. Returns 0 or an error, and what is left after a signal. */
static i32 sleep_until(i32 clock, i64 until, i64 *left) {
    i32 line = line_of(clock);
    for (;;) {
        struct moment m = moment(clock, line);
        i32 result;
        if (m.game >= until) return 0;
        result = real_sleep_until(clock, next_step(&m, until));
        if (result) {
            m = moment(clock, line);
            *left = until > m.game ? until - m.game : 0;
            return result;
        }
    }
}

/* What a function does when its time runs out. */
enum { CODE, CODE_OR_WAKE, ERRNO, ERRNO_OR_WAKE };

/* Most functions say which clock they mean. For the others, the size of the time tells: no monotonic clock gets that
 * far, and the wall clock is always there, except in a time that was over long ago. */
enum { GUESS = -1 };
#define GUESSED(t) ((t)->sec > 1000000000 ? 0 : 1)

/* A wait for something until a time of the game on `clock`. `at` is the position of the time among the arguments. When the
 * short wait ends too early, functions that may wake up without a reason do so: the game checks what it waits
 * for, and nothing that happened between two waits is lost. The others wait again. */
#define WAIT(name, type) \
    static long name(uptr function, long a, long b, long c, u32 at, u32 style, i32 code, i32 clock, struct type *time) { \
        i64 until = LOAD(time); \
        u32 guessed = clock == GUESS; \
        i32 line; \
        if (guessed) clock = GUESSED(time); \
        line = line_of(clock); \
        for (;;) { \
            struct moment m = moment(clock, line); \
            struct type t = *time; \
            i64 step = next_step(&m, until); \
            long result; \
            STORE(&t, step); \
            if (at == 1) result = ((i32(*)(long, struct type *))function)(a, &t); \
            else if (at == 2) result = ((i32(*)(long, long, struct type *))function)(a, b, &t); \
            else if (at == 3) result = ((i32(*)(long, long, long, struct type *))function)(a, b, c, &t); \
            else result = 0; \
            if (style == ERRNO ? result != -1 || *error() != code : result != code) return result; \
            if (m.game >= until) return result; \
            m = moment(clock, line); \
            if (m.game >= until) return result; \
            /* The time was over before it could be by this clock, so the wait is for another one and really over. */ \
            if (guessed && m.real + SECOND / 1000 < step) return result; \
            if (style == CODE_OR_WAKE) return 0; \
        } \
    }
WAIT(wait_narrow, narrow)
#ifndef __x86_64__
WAIT(wait_wide, wide)
#endif

/* A futex with a time at which to stop. */
#define FUTEX(name, type) \
    static long name(long n, long a, long b, long c, struct type *time, long e, long f, i32 clock) { \
        i64 until = LOAD(time); \
        struct moment m = moment(clock, line_of(clock)); \
        struct type t = *time; \
        long result; \
        STORE(&t, next_step(&m, until)); \
        result = ORIGINAL(22, long (*)(long, long, long, long, struct type *, long, long))(n, a, b, c, &t, e, f); \
        if (result != -1 || *error() != ETIMEDOUT) return result; \
        return m.game >= until || moment(clock, line_of(clock)).game >= until ? result : 0; \
    }
FUTEX(futex_narrow, narrow)
#ifndef __x86_64__
FUTEX(futex_wide, wide)
#endif

HOOK long hook_syscall(long n, long a, long b, long c, long d, long e, long f) {
    ENTER(22, ORIGINAL(22, long (*)(long, long, long, long, long, long, long))(n, a, b, c, d, e, f));
#ifdef __x86_64__
    enum { FUTEX_CALL = 202 };
#else
    enum { FUTEX_CALL = 240, FUTEX_WIDE = 422 };
#endif
    enum { WAIT_BITSET = 9, WAITV = 449, REAL_FLAG = 256 };
    i32 clock = b & REAL_FLAG ? 0 : 1;
    if (n == FUTEX_CALL && (b & 127) == WAIT_BITSET && d && VALID((struct narrow *)d, SECOND))
        return futex_narrow(n, a, b, c, (struct narrow *)d, e, f, clock);
    /* Any other clock is an error, which the system reports. */
    if (n == WAITV && d && (e == 0 || e == 1)) {
#ifdef __x86_64__
        if (VALID((struct narrow *)d, SECOND)) return futex_narrow(n, a, b, c, (struct narrow *)d, e, f, (i32)e);
#else
        if (VALID((struct wide *)d, SECOND)) return futex_wide(n, a, b, c, (struct wide *)d, e, f, (i32)e);
#endif
    }
#ifndef __x86_64__
    if (n == FUTEX_WIDE && (b & 127) == WAIT_BITSET && d && VALID((struct wide *)d, SECOND))
        return futex_wide(n, a, b, c, (struct wide *)d, e, f, clock);
#endif
    return ORIGINAL(22, long (*)(long, long, long, long, long, long, long))(n, a, b, c, d, e, f);
}

/* Functions with a structure for time. In 32-bit code there are two of each. */
#define TIMES(H, P, T, SEC, wait) \
    HOOK i32 P##clock_gettime(i32 clock, struct T *t) { \
        i32 line = line_of(clock), result; \
        ENTER(H + 0, ORIGINAL(H + 0, i32(*)(i32, struct T *))(clock, t)); \
        result = ORIGINAL(H + 0, i32(*)(i32, struct T *))(clock, t); \
        if (!result && line >= 0) { \
            i64 game = forward(&data.last[clock & 15].value, convert(line, LOAD(t), 0), most(line)); \
            STORE(t, game); \
        } \
        return result; \
    } \
    HOOK i32 P##gettimeofday(struct T *t, void *zone) { \
        i32 result; \
        ENTER(H + 1, ORIGINAL(H + 1, i32(*)(struct T *, void *))(t, zone)); \
        result = ORIGINAL(H + 1, i32(*)(struct T *, void *))(t, zone); \
        if (!result && t) { \
            i64 real = (i64)t->sec * SECOND + (i64)t->part * 1000; \
            i64 game = forward(&data.last[0].value, convert(REAL, real, 0), SECOND); \
            u32 part; \
            t->sec = divide((u64)game, SECOND, &part); \
            t->part = part / 1000; \
        } \
        return result; \
    } \
    HOOK SEC P##time(SEC *out) { \
        u32 part; \
        SEC now; \
        ENTER(H + 2, ORIGINAL(H + 2, SEC(*)(SEC *))(out)); \
        now = divide((u64)forward(&data.last[0].value, convert(REAL, real_now(0), 0), SECOND), SECOND, &part); \
        if (out) *out = now; \
        return now; \
    } \
    HOOK i32 P##timespec_get(struct T *t, i32 base) { \
        i32 result; \
        ENTER(H + 3, ORIGINAL(H + 3, i32(*)(struct T *, i32))(t, base)); \
        result = ORIGINAL(H + 3, i32(*)(struct T *, i32))(t, base); \
        if (result && (base == 1 || base == 2)) { \
            i32 clock = base - 1, line = line_of(clock); \
            i64 game = forward(&data.last[clock].value, convert(line, LOAD(t), 0), most(line)); \
            STORE(t, game); \
        } \
        return result; \
    } \
    HOOK i32 P##nanosleep(const struct T *time, struct T *rest) { \
        i64 left = 0; \
        i32 result; \
        ENTER(H + 4, ORIGINAL(H + 4, i32(*)(const struct T *, struct T *))(time, rest)); \
        if (!time || !VALID(time, SECOND) || !LOAD(time)) \
            return ORIGINAL(H + 4, i32(*)(const struct T *, struct T *))(time, rest); \
        result = sleep_until(1, moment(1, MONO).game + LOAD(time), &left); \
        if (!result) return 0; \
        if (result == EINTR && rest) STORE(rest, left); \
        *error() = result; \
        return -1; \
    } \
    HOOK i32 P##clock_nanosleep(i32 clock, i32 flags, const struct T *time, struct T *rest) { \
        i64 left = 0; \
        i32 line = line_of(clock), result; \
        ENTER(H + 5, ORIGINAL(H + 5, i32(*)(i32, i32, const struct T *, struct T *))(clock, flags, time, rest)); \
        if (line < 0 || line == RAW || !time || !VALID(time, SECOND) || !LOAD(time)) \
            return ORIGINAL(H + 5, i32(*)(i32, i32, const struct T *, struct T *))(clock, flags, time, rest); \
        if (flags & ABSOLUTE) return sleep_until(clock, LOAD(time), &left); \
        /* For the system, too, the wall clock being set does not change how long this lasts. */ \
        if (line == REAL) clock = 1, line = MONO; \
        result = sleep_until(clock, moment(clock, line).game + LOAD(time), &left); \
        if (result == EINTR && rest) STORE(rest, left); \
        return result; \
    } \
    /* The functions below give up at a time that the game has computed from its own, mostly by the wall clock. */ \
    HOOK i32 P##cond_timedwait(long cond, long mutex, struct T *time) { \
        ENTER(H + 8, ORIGINAL(H + 8, i32(*)(long, long, struct T *))(cond, mutex, time)); \
        if (!VALID(time, SECOND)) return ORIGINAL(H + 8, i32(*)(long, long, struct T *))(cond, mutex, time); \
        return wait(data.original[H + 8], cond, mutex, 0, 2, CODE_OR_WAKE, ETIMEDOUT, GUESS, time); \
    } \
    HOOK i32 P##cond_clockwait(long cond, long mutex, long clock, struct T *time) { \
        ENTER(H + 9, ORIGINAL(H + 9, i32(*)(long, long, long, struct T *))(cond, mutex, clock, time)); \
        if (!VALID(time, SECOND) || (clock != 0 && clock != 1)) \
            return ORIGINAL(H + 9, i32(*)(long, long, long, struct T *))(cond, mutex, clock, time); \
        return wait(data.original[H + 9], cond, mutex, clock, 3, CODE_OR_WAKE, ETIMEDOUT, (i32)clock, time); \
    } \
    HOOK i32 P##cnd_timedwait(long cond, long mutex, struct T *time) { \
        ENTER(H + 20, ORIGINAL(H + 20, i32(*)(long, long, struct T *))(cond, mutex, time)); \
        if (!VALID(time, SECOND)) return ORIGINAL(H + 20, i32(*)(long, long, struct T *))(cond, mutex, time); \
        return wait(data.original[H + 20], cond, mutex, 0, 2, CODE_OR_WAKE, 4, 0, time); \
    } \
    WAIT_FOR_ONE(H + 10, P##sem_timedwait, T, wait, ERRNO, ETIMEDOUT) \
    WAIT_FOR_ONE(H + 12, P##mutex_timedlock, T, wait, CODE, ETIMEDOUT) \
    WAIT_FOR_ONE(H + 14, P##rwlock_timedrdlock, T, wait, CODE, ETIMEDOUT) \
    WAIT_FOR_ONE(H + 15, P##rwlock_timedwrlock, T, wait, CODE, ETIMEDOUT) \
    WAIT_FOR_ONE(H + 21, P##mtx_timedlock, T, wait, CODE, 4) \
    WAIT_WITH_TWO(H + 11, P##sem_clockwait, T, wait, ERRNO, second) \
    WAIT_WITH_TWO(H + 13, P##mutex_clocklock, T, wait, CODE, second) \
    WAIT_WITH_TWO(H + 16, P##rwlock_clockrdlock, T, wait, CODE, second) \
    WAIT_WITH_TWO(H + 17, P##rwlock_clockwrlock, T, wait, CODE, second) \
    WAIT_WITH_TWO(H + 18, P##timedjoin, T, wait, CODE, 0) \
    HOOK i32 P##clockjoin(long thread, long out, long clock, struct T *time) { \
        ENTER(H + 19, ORIGINAL(H + 19, i32(*)(long, long, long, struct T *))(thread, out, clock, time)); \
        if (!time || !VALID(time, SECOND) || (clock != 0 && clock != 1)) \
            return ORIGINAL(H + 19, i32(*)(long, long, long, struct T *))(thread, out, clock, time); \
        return wait(data.original[H + 19], thread, out, clock, 3, CODE, ETIMEDOUT, (i32)clock, time); \
    } \
    HOOK i32 P##timerfd_settime(i32 fd, i32 flags, const struct T *value, struct T *old) { \
        struct T new[2]; \
        ENTER(H + 23, ORIGINAL(H + 23, i32(*)(i32, i32, const struct T *, struct T *))(fd, flags, value, old)); \
        /* Only a time computed from that of the game has to be converted; the second one is the first alarm. */ \
        if (!(flags & ABSOLUTE) || !value || !VALID(&value[1], SECOND) || !LOAD(&value[1])) \
            return ORIGINAL(H + 23, i32(*)(i32, i32, const struct T *, struct T *))(fd, flags, value, old); \
        { \
            i32 clock = GUESSED(&value[1]); \
            struct moment m = moment(clock, line_of(clock)); \
            i64 left = LOAD(&value[1]) - m.game, until; \
            /* As good as never, at any speed. */ \
            if (left > FAR_AWAY) \
                return ORIGINAL(H + 23, i32(*)(i32, i32, const struct T *, struct T *))(fd, flags, value, old); \
            until = left > 0 ? m.real + unscaled(left, m.speed) : m.real; \
            new[0] = value[0]; \
            new[1] = value[1]; \
            /* The last second that fits into a small number. */ \
            if (SMALL(&new[1]) && until > 0x7fffffffLL * SECOND) until = 0x7fffffffLL * SECOND; \
            STORE(&new[1], until); \
        } \
        return ORIGINAL(H + 23, i32(*)(i32, i32, const struct T *, struct T *))(fd, flags, new, old); \
    }

#define WAIT_FOR_ONE(hook, name, T, wait, style, code) \
    HOOK i32 name(long object, struct T *time) { \
        ENTER(hook, ORIGINAL(hook, i32(*)(long, struct T *))(object, time)); \
        if (!VALID(time, SECOND)) return ORIGINAL(hook, i32(*)(long, struct T *))(object, time); \
        return wait(data.original[hook], object, 0, 0, 1, style, code, 0, time); \
    }
/* The second argument is a clock, or where to put the result of a thread; then the clock is the wall clock. */
#define WAIT_WITH_TWO(hook, name, T, wait, style, which) \
    HOOK i32 name(long object, long second, struct T *time) { \
        ENTER(hook, ORIGINAL(hook, i32(*)(long, long, struct T *))(object, second, time)); \
        if (!time || !VALID(time, SECOND) || ((which) != 0 && (which) != 1)) \
            return ORIGINAL(hook, i32(*)(long, long, struct T *))(object, second, time); \
        return wait(data.original[hook], object, second, 0, 2, style, ETIMEDOUT, (i32)(which), time); \
    }

TIMES(0, hook_, narrow, long, wait_narrow)
#ifndef __x86_64__
TIMES(32, wide_, wide, i64, wait_wide)
#endif

HOOK i32 hook_usleep(u32 micros) {
    i64 left = 0;
    i32 result;
    ENTER(6, ORIGINAL(6, i32(*)(u32))(micros));
    if (!micros) return ORIGINAL(6, i32(*)(u32))(micros);
    result = sleep_until(1, moment(1, MONO).game + (i64)micros * 1000, &left);
    if (!result) return 0;
    *error() = result;
    return -1;
}

HOOK u32 hook_sleep(u32 seconds) {
    i64 left = 0;
    u32 part;
    ENTER(7, ORIGINAL(7, u32(*)(u32))(seconds));
    if (!seconds) return 0;
    if (!sleep_until(1, moment(1, MONO).game + (i64)seconds * SECOND, &left)) return 0;
    return (u32)divide((u64)left + SECOND - 1, SECOND, &part);
}

/* When a thread is cancelled, the system goes back through its functions and lets each of them clean up. It would
 * stop at ours, which it does not know, and leave locks of the game locked. So the first time that the game cancels
 * a thread, it is told about them. Programs that never do so are left alone. */
extern const char frames[] __attribute__((visibility("hidden")));

/* A millisecond, straight from the kernel: the functions of the C library are places where a thread can be cancelled,
 * and this one must not be, yet. */
FAST void rest_a_moment(void) {
    long moment[2] = {0, 1000000}, result;
#ifdef __x86_64__
    __asm__ volatile("syscall" : "=a"(result) : "a"(35L), "D"(moment), "S"(0L) : "rcx", "r11", "memory");
#else
    __asm__ volatile("int $0x80" : "=a"(result) : "a"(162), "b"(moment), "c"(0) : "memory");
#endif
    (void)result;
}

HOOK i32 hook_cancel(uptr thread) {
    if (!is_system(__builtin_return_address(0)) && data.open && data.find) {
        if (__sync_bool_compare_and_swap(&data.framed, 0, 1)) {
            /* The one that the C library uses for this, too. It stays loaded. */
            void *library = ((void *(*)(const char *, i32))(uptr)data.open)("libgcc_s.so.1", 2);
            if (library) {
                void (*add)(const void *) = (void (*)(const void *))((void *(*)(void *, const char *))(uptr)data.find)(library, "__register_frame");
                if (add) add(frames);
            }
            *(volatile u8 *)&data.framed = 2;
        } else {
            /* Another thread does it just now. Not forever, because that one may be stopped or killed. */
            u32 tries;
            for (tries = 0; tries < 1000 && *(volatile u8 *)&data.framed == 1; tries++) rest_a_moment();
        }
    }
    return ORIGINAL(31, i32(*)(uptr))(thread);
}

/* ---- Windows ---- */

HOOK WINAPI i32 hook_nt_counter(i64 *counter, i64 *frequency) {
    i32 status = ORIGINAL(24, WINAPI i32(*)(i64 *, i64 *))(counter, frequency);
    use(24);
    if (!status && counter) {
        i64 real = *counter;
        /* Stopar finds out from it which clock of the system this is. */
        *(volatile i64 *)&data.raw = real;
        *counter = forward(&data.last[COUNTER].value, convert(COUNTER, real, 0), 0);
    }
    return status;
}

/* Milliseconds since the start of the system, from the page that Windows shares with all programs. */
FAST u64 real_ticks(void) {
#ifdef __x86_64__
    return *(volatile u64 *)0x7ffe0320;
#else
    volatile u32 *at = (volatile u32 *)0x7ffe0320;
    u32 low, high;
    do {
        high = at[1];
        low = at[0];
    } while (at[2] != high);
    return (u64)high << 32 | low;
#endif
}

static u64 game_ticks(void) {
    u32 rest;
    i64 real = (i64)(real_ticks() * 10000);
    return divide((u64)forward(&data.last[TICKS].value, convert(TICKS, real, 0), 0), 10000, &rest);
}

HOOK WINAPI u32 hook_tick32_nt(void) { use(25); return (u32)game_ticks(); }
HOOK WINAPI u32 hook_tick32_kernel32(void) { use(26); return (u32)game_ticks(); }
HOOK WINAPI u32 hook_tick32_kernelbase(void) { use(27); return (u32)game_ticks(); }
HOOK WINAPI u64 hook_tick64_kernel32(void) { use(28); return game_ticks(); }
HOOK WINAPI u64 hook_tick64_kernelbase(void) { use(29); return game_ticks(); }

FAST struct moment counter_moment(void) {
    struct moment m;
    i64 real = 0;
    ORIGINAL(24, WINAPI i32(*)(i64 *, i64 *))(&real, 0);
    *(volatile i64 *)&data.raw = real;
    m.real = real;
    m.game = latest(&data.last[COUNTER].value, convert(COUNTER, real, &m.speed), 0);
    return m;
}

HOOK WINAPI i32 hook_nt_delay(u32 alertable, const i64 *time) {
    enum { WINDOWS_STEP = STEP / 100 };
    i64 until;
    use(30);
    /* Forever, only a moment for other threads, or until a time of the wall clock, which is not changed. */
    if (!time || *time >= 0 || *time < -(1LL << 60)) return ORIGINAL(30, WINAPI i32(*)(u32, const i64 *))(alertable, time);
    until = counter_moment().game - *time;
    for (;;) {
        struct moment m = counter_moment();
        i64 left = until - m.game, step;
        i32 status;
        if (left <= 0) return 0;
        step = left >= scaled(WINDOWS_STEP, m.speed) ? WINDOWS_STEP : unscaled(left, m.speed);
        step = -step;
        status = ORIGINAL(30, WINAPI i32(*)(u32, const i64 *))(alertable, &step);
        /* Something has woken it up, which the game has asked for. */
        if (status) return status;
    }
}

/* ---- the start of the block ---- */

__asm__(
    ".pushsection .head, \"ax\", @progbits\n"
    ".globl head\n"
    "head:\n"
    ".ascii \"stopar speed v2\\0\"\n"
#define ENTRY(number, name) ".long " #number ", hook_" #name " - head\n"
    HOOKS(ENTRY)
#ifndef __x86_64__
#define ENTRY_WIDE(number, name) ".long " #number ", wide_" #name " - head\n"
    HOOKS_WIDE(ENTRY_WIDE)
#endif
    ".long -1, 0\n"
    ".popsection\n");
