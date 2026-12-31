/* Testovací cíl Stoparu. Po startu zapíše do --report=SOUBOR jeden řádek s adresami známých hodnot
 * a běží, dokud ho někdo neukončí, nejdéle --life sekund.
 *   --hot   navíc vlákno, které volá apply_damage bez přestávky */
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
#define THREAD(name) static DWORD WINAPI name(void *arg)
#define SPAWN(name) CloseHandle(CreateThread(NULL, 0, name, NULL, 0, NULL))
#else
#include <pthread.h>
#include <stdint.h>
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
#define THREAD(name) static void *name(void *arg)
#define SPAWN(name) do { pthread_t t; pthread_create(&t, NULL, name, NULL); } while (0)
#endif

/* Funkce s damage. Od hook_site jsou ve všech variantách stejné bajty:
 *   8b 01     mov eax, [rcx]
 *   29 d0     sub eax, edx
 *   89 01     mov [rcx], eax      (watchpoint hlásí hook_site + 6)
 *   0f 1f 84 00 00 00 00 00  nop  (místo pro 14bajtový absolutní skok)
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
/* Sleep, který skončil dřív, než měl: známka špatně obnoveného syscallu. */
static volatile u64 g_early_sleeps;
static volatile u64 g_sleeps;

THREAD(hot_thread) {
    (void)arg;
    for (;;) {
        apply_damage(&g_hot_hp, 1);
        g_hot_ticks++;
    }
    return 0;
}

static void checked_sleep(int ms) {
    u64 start = now_us();
    sleep_ms(ms);
    /* 1 ms rezerva na zrnitost Sleep ve Windows API */
    if (now_us() - start < (u64)(ms - 1) * 1000) g_early_sleeps++;
}

THREAD(sleep_thread) {
    (void)arg;
    for (;;) {
        checked_sleep(40);
        g_sleeps++;
    }
    return 0;
}

static unsigned long long addr(const volatile void *p) { return (unsigned long long)(size_t)p; }

int main(int argc, char **argv) {
    int i, hot = 0;
    u64 life = 120, start;
    FILE *report = stdout;
    for (i = 1; i < argc; i++) {
        if (!strcmp(argv[i], "--hot")) hot = 1;
        if (!strncmp(argv[i], "--life=", 7)) life = atoi(argv[i] + 7);
        if (!strncmp(argv[i], "--report=", 9) && !(report = fopen(argv[i] + 9, "w"))) return 1;
    }
    g_chain = calloc(1, sizeof(struct outer));
    g_chain->inner = calloc(1, sizeof(struct inner));
    g_chain->inner->hp = 4242;
    start = now_us();
    SPAWN(sleep_thread);
    if (hot) SPAWN(hot_thread);

    fprintf(report, "STOPAR-TARGET bits=%x hp=%llx hp_float=%llx noise=%llx ticks=%llx elapsed_us=%llx scratch=%llx "
           "chain=%llx hot_ticks=%llx early_sleeps=%llx sleeps=%llx hook_site=%llx .\n",
           (int)sizeof(void *) * 8, addr(&g_hp), addr(&g_hp_float), addr(&g_noise), addr(&g_ticks),
           addr(&g_elapsed_us), addr(&g_scratch), addr(&g_chain), addr(&g_hot_ticks), addr(&g_early_sleeps),
           addr(&g_sleeps), addr(hook_site));
    fflush(report);

    while (now_us() - start < life * 1000000) {
        apply_damage(&g_hp, 1);
        g_hp_float -= 0.5f;
        g_noise = rand();
        g_elapsed_us = now_us() - start;
        g_ticks++;
        /* Do hlavního vlákna helper vkládá syscall, většinou právě uprostřed čekání. */
        checked_sleep(5);
    }
    return 0;
}
