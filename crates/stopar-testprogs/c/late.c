/* A library that the test target loads only later, like a game with its map. */
#ifdef _WIN32
#define OPEN __declspec(dllexport)
#else
#define OPEN __attribute__((visibility("default")))
#endif

OPEN volatile int late_value = 1000;
/* Makes the library larger than what may be put in its place. */
OPEN volatile char late_room[0x20000] = {1};

OPEN void late_hit(int amount) { late_value -= amount; }
