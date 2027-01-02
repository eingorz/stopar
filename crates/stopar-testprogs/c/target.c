/* Stopar's test target. After starting it writes one line with addresses of known values to
 * --report=FILE and runs until somebody ends it, at most --life seconds.
 *   --hot      also a thread that calls apply_damage without a pause
 *   --fill=MB  also a block of memory with a mix of values, for measurements
 *   --world    also a player whose health is behind pointers, at other addresses in each run
 *   --crowd=N  also N threads that only sleep
 *   --forever  also a thread that waits for something that never happens
 *   --time     also threads that ask for the time in all ways, and one that waits with a limit
 *   --silent   never asks for the time once it runs
 *   --late=FILE  the library for the actions that load one
 *   --also=FILE  a library to load at once, as often as needed
 *   --graph=N  also N thousand objects with pointers to each other, for measurements */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#ifdef _WIN32
#include <windows.h>
typedef unsigned __int64 u64;
static void sleep_ms(int ms) { Sleep(ms); }
static u64 now_us(void) {
    LARGE_INTEGER c, f;
    QueryPerformanceCounter(&c);
    QueryPerformanceFrequency(&f);
    return (u64)(c.QuadPart / f.QuadPart) * 1000000 + (u64)(c.QuadPart % f.QuadPart) * 1000000 / f.QuadPart;
}
enum { PAGE = 4096 };
static char *pages(size_t size) { return VirtualAlloc(NULL, size, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE); }
static void make_read_only(char *page) {
    DWORD old;
    VirtualProtect(page, PAGE, PAGE_READONLY, &old);
}
static void make_writable_code(char *page) {
    DWORD old;
    VirtualProtect(page, PAGE, PAGE_EXECUTE_READWRITE, &old);
}
static void free_pages(char *start, size_t size) {
    (void)size;
    VirtualFree(start, 0, MEM_RELEASE);
}
#define THREAD(name) static DWORD WINAPI name(void *arg)
#define SPAWN(name) CloseHandle(CreateThread(NULL, 0, name, NULL, 0, NULL))
static void *open_library(const char *file) { return LoadLibraryA(file); }
static void *find_in(void *library, const char *name) { return (void *)GetProcAddress(library, name); }
static void close_library(void *library) { FreeLibrary(library); }
/* So that the library has to go elsewhere. */
static void *take_place(char *at) { return VirtualAlloc(at, 0x10000, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE); }
#else
#include <dlfcn.h>
#include <pthread.h>
#include <sys/prctl.h>
#include <unistd.h>
#include <stdint.h>
#include <sys/mman.h>
#include <time.h>
typedef uint64_t u64;
static void sleep_ms(int ms) {
    struct timespec t = {ms / 1000, (ms % 1000) * 1000000L};
    nanosleep(&t, NULL);
}
static u64 now_us(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (u64)t.tv_sec * 1000000 + t.tv_nsec / 1000;
}
enum { PAGE = 4096 };
static char *pages(size_t size) {
    char *start = mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    return start == MAP_FAILED ? NULL : start;
}
static void make_read_only(char *page) { mprotect(page, PAGE, PROT_READ); }
static void make_writable_code(char *page) { mprotect(page, PAGE, PROT_READ | PROT_WRITE | PROT_EXEC); }
static void free_pages(char *start, size_t size) { munmap(start, size); }
static void *open_library(const char *file) { return dlopen(file, RTLD_NOW); }
static void *find_in(void *library, const char *name) { return dlsym(library, name); }
static void close_library(void *library) { dlclose(library); }
static void *take_place(char *at) {
    void *start = mmap(at, PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED_NOREPLACE, -1, 0);
    return start == MAP_FAILED ? NULL : start;
}
#define THREAD(name) static void *name(void *arg)
#define SPAWN(name) do { pthread_t t; pthread_create(&t, NULL, name, NULL); } while (0)
#endif

/* The damage function. From hook_site on, all variants have the same bytes:
 *   8b 01     mov eax, [rcx]
 *   29 d0     sub eax, edx
 *   89 01     mov [rcx], eax      (the watchpoint reports hook_site + 6)
 *   0f 1f 84 00 00 00 00 00  nop  (room for a 14-byte absolute jump)
 *   c3        ret */
#if defined(_WIN32) && defined(__i386__)
#define SYM(x) "_" #x
#else
#define SYM(x) #x
#endif
__asm__(
    ".text\n"
    ".globl " SYM(apply_damage) "\n"
    ".globl " SYM(hook_site) "\n"
    SYM(apply_damage) ":\n"
#if defined(__i386__)
    "movl 4(%esp), %ecx\n"
    "movl 8(%esp), %edx\n"
#elif !defined(_WIN32)
    "movq %rdi, %rcx\n"
    "movl %esi, %edx\n"
#endif
    SYM(hook_site) ":\n"
    ".byte 0x8b, 0x01, 0x29, 0xd0, 0x89, 0x01\n"
    ".byte 0x0f, 0x1f, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00\n"
    "ret\n");
extern void apply_damage(volatile int *hp, int amount);
extern char hook_site[];

/* What the examples in the skill for agents change, with the same bytes in all variants, pointer in cx and amount in dx:
 *   01 51 08  add [rcx+8], edx  in earn     29 51 08  sub [rcx+8], edx  in hurt, for the player and for enemies
 *   8b 41 08  mov eax, [rcx+8]
 *   c3        ret */
#if defined(__i386__)
#define ARGUMENTS "movl 4(%esp), %ecx\n movl 8(%esp), %edx\n"
#elif !defined(_WIN32)
#define ARGUMENTS "movq %rdi, %rcx\n movl %esi, %edx\n"
#else
#define ARGUMENTS ""
#endif
__asm__(
    ".text\n"
    ".globl " SYM(earn) "\n"
    ".globl " SYM(hurt) "\n"
    SYM(earn) ":\n" ARGUMENTS
    ".byte 0x01, 0x51, 0x08, 0x8b, 0x41, 0x08, 0xc3\n"
    SYM(hurt) ":\n" ARGUMENTS
    ".byte 0x29, 0x51, 0x08, 0x8b, 0x41, 0x08, 0xc3\n");
struct unit { int id, team, amount; };
extern int earn(volatile struct unit *wallet, int amount);
extern int hurt(volatile struct unit *who, int amount);
/* Money, then the player with team 1 and an enemy with team 2. */
static volatile struct unit g_units[3] = {{1, 0, 100}, {2, 1, 1000}, {3, 2, 1000}};

/* Known accesses for watchpoints. Each instruction has a name, and each thread runs it a known number of
 * times and then ends at once. */
enum { WRITES = 30, READS = 20, ADDS = 10, COPIES = 3, POKERS = 3 };
#define SITE(name) ".globl " SYM(name) "\n" SYM(name) ":\n"
extern char poke_write[], poke_read[], poke_add[], poke_copy[], poke_call[];
static volatile int g_poked[16] __attribute__((aligned(64)));
static int g_source[16];
static volatile int g_pokers;
static void nothing(void) {}
static void (*volatile g_call)(void) = nothing;

__attribute__((noinline, noclone)) static void poke(volatile int *at) {
    int i, value;
    for (i = 0; i < WRITES; i++) __asm__ volatile(SITE(poke_write) "movl %1, (%0)\n" : : "r"(at), "r"(i) : "memory");
    for (i = 0; i < READS; i++) __asm__ volatile(SITE(poke_read) "movl (%1), %0\n" : "=r"(value) : "r"(at) : "memory");
    for (i = 0; i < ADDS; i++) __asm__ volatile(SITE(poke_add) "lock addl $1, (%0)\n" : : "r"(at) : "memory", "cc");
    for (i = 0; i < COPIES; i++) {
        void *to = (void *)(at - 4), *from = g_source;
        size_t count = sizeof(g_source) / 2;
        __asm__ volatile(SITE(poke_copy) "rep movsb\n" : "+D"(to), "+S"(from), "+c"(count) : : "memory");
    }
}

THREAD(poke_thread) {
    (void)arg;
    poke(&g_poked[4]);
    __sync_fetch_and_add(&g_pokers, 1);
    return 0;
}

/* All ways to ask for the time, in microseconds. The latest answer any thread got is kept for each; a later one that
 * is lower means that time went back. */
#ifdef _WIN32
enum { WAYS = 4 };
static DWORD (WINAPI *g_time_get_time)(void);
static u64 ask(int way) {
    switch (way) {
    case 0: return now_us();
    case 1: return GetTickCount64() * 1000;
    /* These two start again after 49 days, which no test meets. */
    case 2: return (u64)GetTickCount() * 1000;
    default: return (u64)g_time_get_time() * 1000;
    }
}
static void wait_a_bit(void) {
    static HANDLE never;
    if (!never) never = CreateEventA(NULL, TRUE, FALSE, NULL);
    WaitForSingleObject(never, 20);
    SleepEx(20, TRUE);
}
#else
#include <errno.h>
#include <semaphore.h>
#include <sys/time.h>
enum { WAYS = 7 };
static u64 ask(int way) {
    static const int clocks[] = {CLOCK_MONOTONIC, CLOCK_MONOTONIC_RAW, CLOCK_BOOTTIME, CLOCK_REALTIME, CLOCK_MONOTONIC_COARSE};
    struct timespec t;
    struct timeval v;
    if (way == 5) {
        gettimeofday(&v, NULL);
        return (u64)v.tv_sec * 1000000 + v.tv_usec;
    }
    if (way == 6) return (u64)time(NULL) * 1000000;
    clock_gettime(clocks[way], &t);
    return (u64)t.tv_sec * 1000000 + t.tv_nsec / 1000;
}
/* Until a time computed from what the clock says, as games do. */
static void wait_a_bit(void) {
    static pthread_mutex_t mutex = PTHREAD_MUTEX_INITIALIZER;
    static pthread_cond_t cond = PTHREAD_COND_INITIALIZER;
    static sem_t semaphore;
    struct timespec until;
    clock_gettime(CLOCK_REALTIME, &until);
    until.tv_nsec += 20000000;
    if (until.tv_nsec >= 1000000000) until.tv_nsec -= 1000000000, until.tv_sec++;
    pthread_mutex_lock(&mutex);
    while (pthread_cond_timedwait(&cond, &mutex, &until) != ETIMEDOUT) {}
    pthread_mutex_unlock(&mutex);
    until.tv_nsec += 20000000;
    if (until.tv_nsec >= 1000000000) until.tv_nsec -= 1000000000, until.tv_sec++;
    while (sem_timedwait(&semaphore, &until) && errno == EINTR) {}
}
#endif
/* What is unusual about waits, for the code that changes the speed. The results are numbers in g_checked. */
static volatile u64 g_checked[12];
#ifndef _WIN32
#include <linux/futex.h>
#include <sys/syscall.h>
#include <sys/timerfd.h>
static pthread_mutex_t g_check_mutex = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t g_check_cond = PTHREAD_COND_INITIALIZER;
static sem_t g_check_semaphore;
static volatile u64 g_released;

/* Runs when the thread leaves the function, also when it is cancelled, like a destructor in C++. */
static void release(pthread_mutex_t **mutex) {
    pthread_mutex_unlock(*mutex);
    __sync_fetch_and_add(&g_released, 1);
}

static void *cancelled(void *how) {
    static pthread_mutex_t mutexes[3] = {PTHREAD_MUTEX_INITIALIZER, PTHREAD_MUTEX_INITIALIZER, PTHREAD_MUTEX_INITIALIZER};
    pthread_mutex_t *mutex __attribute__((cleanup(release))) = &mutexes[(size_t)how];
    struct timespec until;
    pthread_mutex_lock(mutex);
    clock_gettime(CLOCK_REALTIME, &until);
    until.tv_sec += 1000;
    if (how == (void *)0) while (!pthread_cond_timedwait(&g_check_cond, mutex, &until)) {}
    else if (how == (void *)1) while (sem_timedwait(&g_check_semaphore, &until)) {}
    else for (;;) sleep(1000);
    return mutex;
}

static void check_waits(void) {
    /* A time of the wall clock that was over long ago, but larger than any time since the start of the system. */
    struct timespec old = {900000000, 0}, half = {500000000, 0};
    struct itimerspec alarm = {{0, 0}, {0, 0}}, left;
    pthread_t threads[3];
    static int word;
    size_t i;
    int fd = timerfd_create(CLOCK_REALTIME, 0);
    g_released = 0;
    pthread_mutex_lock(&g_check_mutex);
    g_checked[0] = sem_timedwait(&g_check_semaphore, &old) == -1 && errno == ETIMEDOUT;
    g_checked[1] = pthread_mutex_timedlock(&g_check_mutex, &half) == ETIMEDOUT;
    g_checked[2] = pthread_cond_timedwait(&g_check_cond, &g_check_mutex, &old) == ETIMEDOUT;
    g_checked[3] = syscall(SYS_futex, &word, FUTEX_WAIT_BITSET | FUTEX_CLOCK_REALTIME, 0, &old, NULL, -1) == -1 && errno == ETIMEDOUT;
    pthread_mutex_unlock(&g_check_mutex);
    /* As good as never: seventeen years, and the last second a small number can hold. */
    clock_gettime(CLOCK_REALTIME, &old);
    alarm.it_value.tv_sec = 2147483647;
    g_checked[4] = !timerfd_settime(fd, TFD_TIMER_ABSTIME, &alarm, NULL) && !timerfd_gettime(fd, &left)
        && left.it_value.tv_sec > 100000000;
    alarm.it_value.tv_sec = old.tv_sec + 300000000 < 2147483000 ? old.tv_sec + 300000000 : 2147483000;
    /* Nine years are still one at ten times the speed. */
    g_checked[5] = !timerfd_settime(fd, TFD_TIMER_ABSTIME, &alarm, NULL) && !timerfd_gettime(fd, &left)
        && left.it_value.tv_sec > 20000000;
    close(fd);
    for (i = 0; i < 3; i++) pthread_create(&threads[i], NULL, cancelled, (void *)i);
    usleep(100000);
    for (i = 0; i < 3; i++) pthread_cancel(threads[i]);
    for (i = 0; i < 3; i++) {
        void *result;
        pthread_join(threads[i], &result);
        g_checked[6] += result == PTHREAD_CANCELED;
    }
    g_checked[7] = g_released;
}
#else
static void check_waits(void) {}
#endif
static volatile u64 g_time[8] __attribute__((aligned(64)));
static volatile u64 g_backwards;
/* How many times the thread below has waited, and the longest wait by the clock of the program. */
static volatile u64 g_waits;
static volatile u64 g_longest_wait;

THREAD(time_thread) {
    unsigned round = 0;
    (void)arg;
    for (;;) {
        int way = (int)(round++ % WAYS);
        u64 before = __sync_val_compare_and_swap(&g_time[way], 0, 0), now = ask(way);
        if (now < before) __sync_fetch_and_add(&g_backwards, 1);
        while (now > before) {
            u64 seen = __sync_val_compare_and_swap(&g_time[way], before, now);
            if (seen == before) break;
            before = seen;
        }
        if (round % 512 == 0) sleep_ms(1);
    }
    return 0;
}

THREAD(wait_thread) {
    (void)arg;
    for (;;) {
        u64 start = now_us(), took;
        wait_a_bit();
        took = now_us() - start;
        if (took > g_longest_wait) g_longest_wait = took;
        g_waits++;
    }
    return 0;
}

struct inner { char pad[0x2c]; int hp; };
struct outer { char pad[0x18]; struct inner *inner; };

static volatile int g_hp = 1000000;
static volatile float g_hp_float = 1000.0f;
static volatile int g_noise;
static volatile u64 g_ticks;
static volatile u64 g_elapsed_us;
static volatile u64 g_scratch = 0x1122334455667788ULL;
static struct outer *volatile g_chain;
static volatile int g_hot_hp;
static volatile u64 g_hot_ticks;
/* The busy thread works with g_hot_hp only once in so many rounds, otherwise with g_hot_other. */
static volatile int g_hot_every = 1;
static volatile int g_hot_other;
/* A Sleep that ended too early: a sign of a badly restored syscall. */
static volatile u64 g_early_sleeps;
static volatile u64 g_sleeps;

/* Values for scans. An action of the player is a number written to g_action; g_actions counts
 * those that are done. */
static volatile unsigned char g_byte = 200;
static volatile short g_short = -12345;
static volatile u64 g_long = 0x0123456789abcdefULL;
static volatile double g_double = 1234.5;
static volatile float g_health = 100.0f;
static volatile int g_health_int = 100;
static volatile char g_name[] = "Stopar Test Player";
static volatile unsigned short g_wide_name[] = {'S', 't', 'o', 'p', 'a', 'r', ' ', 'W', 'i', 'd', 'e', 0};
static volatile unsigned char g_bytes[] = {0xde, 0xc0, 0x57, 0x0b, 0xa2, 0x11, 0xfe, 0xca};
static volatile int g_action;
static volatile int g_actions;
enum { TAKE_DAMAGE = 1, FREE_MEMORY = 2, RESTART = 3, DISABLE_DUMPS = 4, POKE = 5, USE_UP_MEMORY = 6, CHECK_WAITS = 7, FIGHT = 8,
    LOAD_LATE = 9, UNLOAD_LATE = 10, MOVE_LATE = 11, HIT_LATE = 12, OPEN_LATE = 13 };
static char **g_argv;

/* A library that is loaded only when a test asks for it, as games do with a map. Where its value and its function are,
 * and a number for everything that went well. */
static const char *g_late_file;
static void *g_late_library;
static volatile u64 g_late[3];

static void load_late(void) {
    g_late_library = open_library(g_late_file);
    if (!g_late_library) return;
    g_late[0] = (u64)(size_t)find_in(g_late_library, "late_value");
    g_late[1] = (u64)(size_t)find_in(g_late_library, "late_hit");
    g_late[2]++;
}

static void unload_late(void) {
    close_library(g_late_library);
    g_late_library = NULL;
    g_late[2]++;
}

/* Four pages, the last one read-only. An int crosses the border of the first two pages and
 * another one the border of the writable part. */
static char *g_arena;
static char *g_doomed;
#define CROSSING 0x5afe1234

static void put_int(char *at, int value) { memcpy(at, &value, sizeof(value)); }

/* A small game world. The health of the player has two paths that always lead to it:
 *   g_world -> +38 level -> +2B0 player -> +1A0
 *   g_engine -> +20 world -> +38 level -> +2B0 player -> +1A0
 * and others that depend on the run: a random slot of g_recent and of the list of entities. Pointers back
 * to the level and the world make cycles. */
struct player { char pad0[8]; struct level *level; char pad1[0x190]; float health; int health_int; };
struct world { char pad0[8]; struct engine *engine; struct player **entities; char pad1[0x38 - 8 - 2 * sizeof(void *)]; struct level *level; };
struct level { char pad0[8]; struct world *world; char pad1[0x2b0 - 8 - sizeof(void *)]; struct player *player; };
struct engine { char pad[0x20]; struct world *world; };
static struct world *volatile g_world;
static struct engine *volatile g_engine;
static struct player *volatile g_recent[8];
static float *volatile g_shown_health;
static u64 g_random;
static void *volatile g_lost;

static unsigned pick(unsigned end) {
    g_random ^= g_random << 13;
    g_random ^= g_random >> 7;
    g_random ^= g_random << 17;
    return (unsigned)(g_random >> 20) % end;
}

/* Memory at an address that is different in each run, even where the system does not see to it. */
static void *scattered(size_t size) {
    unsigned i, count = pick(60);
    for (i = 0; i < count; i++) {
        /* Remembered, or the compiler would leave the allocation out. */
        g_lost = malloc(16 + pick(3000));
    }
    if (!pages(((size_t)1 + pick(40)) << 16)) exit(1);
    return calloc(1, size);
}

static void make_world(void) {
    struct player *player, *others[31];
    struct level *level;
    struct world *world;
    int i;
    g_random = now_us() * 2654435761u ^ (u64)(size_t)&i ^ (u64)(size_t)malloc(1) ^ 88172645463325252ULL;
    for (i = 0; i < 10; i++) pick(2);
    world = scattered(sizeof(*world));
    level = scattered(sizeof(*level));
    player = scattered(sizeof(*player));
    world->entities = scattered(32 * sizeof(void *));
    for (i = 0; i < 31; i++) others[i] = scattered(sizeof(*player));
    g_engine = scattered(sizeof(struct engine));
    g_engine->world = world;
    world->engine = g_engine;
    world->level = level;
    level->world = world;
    level->player = player;
    player->level = level;
    player->health = 100.0f;
    player->health_int = 100;
    for (i = 0; i < 32; i++) world->entities[i] = others[i % 31];
    world->entities[pick(32)] = player;
    for (i = 0; i < 31; i++) others[i]->level = level;
    for (i = 0; i < 8; i++) g_recent[i] = others[i];
    g_recent[pick(8)] = player;
    /* What the screen shows is another copy, and changing it does nothing. */
    g_shown_health = scattered(64);
    *g_shown_health = 100.0f;
    g_world = world;
}

/* Objects of 96 bytes: three pointers to others, the rest are small numbers. Every module of a real game
 * has many static pointers; here there are 64. */
struct object { struct object *to[3]; int data[18]; };
static struct object *volatile g_roots[64];
static struct object *g_objects;

static void make_graph(size_t count) {
    u64 state = 42;
    size_t i, k;
    g_objects = (struct object *)pages(count * sizeof(struct object));
    if (!g_objects) exit(1);
    for (i = 0; i < count + 64; i++) {
        for (k = 0; k < 3; k++) {
            size_t to;
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            /* Most lead to objects nearby, as if they were made together. */
            to = k == 0 ? (size_t)(state >> 8) % count : (i + (size_t)(state >> 8) % 4096) % count;
            if (i < count) g_objects[i].to[k] = &g_objects[to];
            else g_roots[i - count] = &g_objects[to];
        }
        if (i < count) for (k = 0; k < 18; k++) g_objects[i].data[k] = (int)(state >> k & 0xff);
    }
}

/* Takes nearly all addresses a 32-bit program has, writes there and gives them back. */
static void use_up_memory(void) {
    enum { BLOCK = 1 << 20, MOST = 4000 };
    static char *blocks[MOST];
    int i, count = 0;
    while (count < MOST && (blocks[count] = pages(BLOCK))) memset(blocks[count++], 0x5a, PAGE);
    for (i = 0; i < count; i++) free_pages(blocks[i], BLOCK);
}

static void act(void) {
    int action = g_action;
    if (!action) return;
    g_action = 0;
    if (action == TAKE_DAMAGE) {
        g_health -= 13.0f;
        g_health_int -= 13;
        if (g_world) {
            struct player *player = g_world->level->player;
            player->health -= 13.0f;
            player->health_int -= 13;
            *g_shown_health = player->health;
        }
    } else if (action == POKE) {
        int i;
        poke(&g_poked[4]);
        __asm__ volatile(SITE(poke_call) "call *%0\n" : : "m"(g_call) : "memory", "cc", "ax", "cx", "dx"
#ifdef __x86_64__
            , "r8", "r9", "r10", "r11"
#endif
        );
        for (i = 0; i < POKERS; i++) SPAWN(poke_thread);
    } else if (action == FIGHT) {
        earn(&g_units[0], 10);
        hurt(&g_units[1], 7);
        hurt(&g_units[2], 7);
    } else if (action == LOAD_LATE) {
        load_late();
    } else if (action == UNLOAD_LATE) {
        unload_late();
    } else if (action == MOVE_LATE) {
        char *before = (char *)((size_t)g_late[0] & ~(size_t)(PAGE - 1));
        unload_late();
        if (take_place(before)) load_late();
    } else if (action == OPEN_LATE) {
        /* As some protections leave it behind. */
        make_writable_code((char *)((size_t)g_late[1] & ~(size_t)(PAGE - 1)));
    } else if (action == HIT_LATE) {
        ((void (*)(int))(size_t)g_late[1])(7);
    } else if (action == CHECK_WAITS) {
        check_waits();
    } else if (action == USE_UP_MEMORY) {
        use_up_memory();
    } else if (action == FREE_MEMORY && g_doomed) {
        free_pages(g_doomed, PAGE);
        g_doomed = NULL;
    }
#ifndef _WIN32
    /* The same process goes on as a new program. */
    if (action == RESTART) execv("/proc/self/exe", g_argv);
    if (action == DISABLE_DUMPS) prctl(PR_SET_DUMPABLE, 0);
#endif
    g_actions++;
}

/* 40 % zeros, 25 % small integers, 20 % floats, 15 % random bytes, in blocks of 4 kB. */
static void fill(char *start, size_t size) {
    u64 state = 42;
    size_t page, i;
    for (page = 0; page < size / PAGE; page++) {
        u64 *words = (u64 *)(start + page * PAGE);
        int kind = (int)(page * 7919 % 100);
        for (i = 0; i < PAGE / 8; i++) {
            float pair[2];
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            pair[0] = (float)(state % 1000) / 4.0f;
            pair[1] = (float)(state / 1000 % 200);
            if (kind < 40) words[i] = 0;
            else if (kind < 65) words[i] = (state & 0x3ff) | (state >> 40 & 0xff) << 32;
            else if (kind < 85) memcpy(&words[i], pair, 8);
            else words[i] = state;
        }
    }
}

THREAD(hot_thread) {
    int round = 0;
    (void)arg;
    for (;;) {
        int now = ++round >= g_hot_every;
        apply_damage(now ? &g_hot_hp : &g_hot_other, 1);
        if (now) round = 0;
        g_hot_ticks++;
    }
    return 0;
}

/* On a busy computer, Sleep in Proton ends up to 1.9 ms early now and then, in several programs at once and also when
 * nothing of Stopar runs. One that was interrupted ends early by any part of its time. So that the tolerance hides no more
 * of those than the 1 ms in native programs, it is the same part of the time: everything is three times as long. */
#ifdef _WIN32
enum { SLEEP_TOLERANCE = 3, SHORT_SLEEP = 15, LONG_SLEEP = 120 };
#else
enum { SLEEP_TOLERANCE = 1, SHORT_SLEEP = 5, LONG_SLEEP = 40 };
#endif
static void checked_sleep(int ms) {
    u64 start = now_us();
    sleep_ms(ms);
    if (now_us() - start < (u64)(ms - SLEEP_TOLERANCE) * 1000) g_early_sleeps++;
}

THREAD(sleep_thread) {
    (void)arg;
    for (;;) {
        checked_sleep(LONG_SLEEP);
        g_sleeps++;
    }
    return 0;
}

THREAD(idle_thread) {
    (void)arg;
    for (;;) sleep_ms(100);
    return 0;
}

THREAD(waiting_thread) {
    (void)arg;
#ifdef _WIN32
    WaitForSingleObject(CreateEventA(NULL, TRUE, FALSE, NULL), INFINITE);
#else
    for (;;) pause();
#endif
    return 0;
}

static unsigned long long addr(const volatile void *p) { return (unsigned long long)(size_t)p; }

int main(int argc, char **argv) {
    int i, hot = 0, times = 0, silent = 0, forever = 0, fill_mb = 0, world = 0, graph = 0, crowd = 0;
    u64 life = 120, start;
    FILE *report = stdout;
    g_argv = argv;
    for (i = 1; i < argc; i++) {
        if (!strcmp(argv[i], "--hot")) hot = 1;
        if (!strncmp(argv[i], "--also=", 7) && !open_library(argv[i] + 7)) return 1;
        if (!strncmp(argv[i], "--late=", 7)) g_late_file = argv[i] + 7;
        if (!strncmp(argv[i], "--life=", 7)) life = atoi(argv[i] + 7);
        if (!strcmp(argv[i], "--world")) world = 1;
        if (!strcmp(argv[i], "--time")) times = 1;
        if (!strcmp(argv[i], "--silent")) silent = 1;
        if (!strcmp(argv[i], "--forever")) forever = 1;
        if (!strncmp(argv[i], "--crowd=", 8)) crowd = atoi(argv[i] + 8);
        if (!strncmp(argv[i], "--graph=", 8)) graph = atoi(argv[i] + 8);
        if (!strncmp(argv[i], "--fill=", 7)) fill_mb = atoi(argv[i] + 7);
        if (!strncmp(argv[i], "--report=", 9) && !(report = fopen(argv[i] + 9, "w"))) return 1;
    }
    g_chain = calloc(1, sizeof(struct outer));
    g_chain->inner = calloc(1, sizeof(struct inner));
    g_chain->inner->hp = 4242;
    g_arena = pages(4 * PAGE);
    g_doomed = pages(PAGE);
    if (!g_arena || !g_doomed) return 1;
    put_int(g_arena + PAGE - 2, CROSSING);
    put_int(g_arena + 3 * PAGE - 2, CROSSING);
    make_read_only(g_arena + 3 * PAGE);
    put_int(g_doomed + 16, CROSSING);
    if (fill_mb) {
        char *block = pages((size_t)fill_mb << 20);
        if (!block) return 1;
        fill(block, (size_t)fill_mb << 20);
    }
    if (world) make_world();
    if (graph) make_graph((size_t)graph * 1000);
    start = now_us();
    if (!silent) SPAWN(sleep_thread);
    if (hot) SPAWN(hot_thread);
    if (forever) SPAWN(waiting_thread);
    if (times) {
#ifdef _WIN32
        g_time_get_time = (void *)GetProcAddress(LoadLibraryA("winmm.dll"), "timeGetTime");
        if (!g_time_get_time) return 1;
#endif
        for (i = 0; i < 4; i++) SPAWN(time_thread);
        SPAWN(wait_thread);
    }
    for (i = 0; i < crowd; i++) SPAWN(idle_thread);

    fprintf(report, "STOPAR-TARGET bits=%x hp=%llx hp_float=%llx noise=%llx ticks=%llx elapsed_us=%llx scratch=%llx "
           "chain=%llx hot_ticks=%llx early_sleeps=%llx sleeps=%llx hook_site=%llx ",
           (int)sizeof(void *) * 8, addr(&g_hp), addr(&g_hp_float), addr(&g_noise), addr(&g_ticks),
           addr(&g_elapsed_us), addr(&g_scratch), addr(&g_chain), addr(&g_hot_ticks), addr(&g_early_sleeps),
           addr(&g_sleeps), addr(hook_site));
    fprintf(report, "byte=%llx short=%llx long=%llx double=%llx health=%llx health_int=%llx name=%llx wide_name=%llx "
           "bytes=%llx action=%llx actions=%llx arena=%llx doomed=%llx ",
           addr(&g_byte), addr(&g_short), addr(&g_long), addr(&g_double), addr(&g_health), addr(&g_health_int),
           addr(g_name), addr(g_wide_name), addr(g_bytes), addr(&g_action), addr(&g_actions), addr(g_arena),
           addr(g_doomed));
    fprintf(report, "hot_hp=%llx hot_every=%llx poked=%llx pokers=%llx call=%llx poke_write=%llx poke_read=%llx poke_add=%llx "
           "poke_copy=%llx poke_call=%llx ",
           addr(&g_hot_hp), addr(&g_hot_every), addr(&g_poked[4]), addr(&g_pokers), addr(&g_call), addr(poke_write), addr(poke_read),
           addr(poke_add), addr(poke_copy), addr(poke_call));
    fprintf(report, "checked=%llx units=%llx late=%llx ", addr(g_checked), addr(g_units), addr(g_late));
    fprintf(report, "time=%llx backwards=%llx waits=%llx longest_wait=%llx ", addr(g_time), addr(&g_backwards),
           addr(&g_waits), addr(&g_longest_wait));
    fprintf(report, "player_health=%llx shown_health=%llx world=%llx engine=%llx object=%llx .\n",
           addr(world ? &g_world->level->player->health : NULL), addr(g_shown_health), addr(&g_world),
           addr(&g_engine), addr(graph ? &g_objects[(size_t)graph * 700].data[4] : NULL));
    fflush(report);

    for (i = 0; silent && i < (int)life * 20; i++) {
        g_ticks++;
        sleep_ms(50);
    }
    while (now_us() - start < life * 1000000) {
        apply_damage(&g_hp, 1);
        g_hp_float -= 0.5f;
        g_noise = rand();
        g_elapsed_us = now_us() - start;
        g_ticks++;
        act();
        /* The helper injects its syscall into the main thread, mostly in the middle of this wait. */
        checked_sleep(SHORT_SLEEP);
    }
    return 0;
}
