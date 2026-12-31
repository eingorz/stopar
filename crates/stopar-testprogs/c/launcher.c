/* Napodobenina launcheru: spustí program z argumentů a čeká na něj. */
#include <string.h>
#include <windows.h>

int main(int argc, char **argv) {
    char cmd[4096] = "";
    int i;
    STARTUPINFOA si = {sizeof(si)};
    PROCESS_INFORMATION pi;
    for (i = 1; i < argc; i++) {
        strcat(cmd, i > 1 ? " \"" : "\"");
        strcat(cmd, argv[i]);
        strcat(cmd, "\"");
    }
    if (!CreateProcessA(NULL, cmd, NULL, NULL, FALSE, 0, NULL, NULL, &si, &pi)) return 1;
    WaitForSingleObject(pi.hProcess, INFINITE);
    return 0;
}
