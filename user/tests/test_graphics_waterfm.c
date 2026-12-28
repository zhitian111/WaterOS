/* Drive the real directory and file actions without starting a Nano-X server. */
#include <assert.h>
#include <unistd.h>

static int emulator_installed;
static int launches;
static int check_emulator(const char *path, int mode);
static pid_t record_fork(void) { ++launches; return 123; }

#define main waterfm_main
#define access check_emulator
#define fork record_fork
#include "main.c"
#undef fork
#undef access
#undef main

static int check_emulator(const char *path, int mode) {
    assert(!strcmp(path, "/usr/bin/water-mgba") && mode == X_OK);
    return emulator_installed ? 0 : -1;
}

static void activate(const char *name) {
    for (size_t i = 0; i < entry_count; ++i) {
        if (!strcmp(entries[i].name, name)) {
            selected = i;
            activate_selected();
            return;
        }
    }
    assert(!"entry missing");
}

int main(void) {
    assert(getcwd(cwd, sizeof(cwd)));
    load_directory();
    activate("test.gba");
    assert(!launches && strstr(status, "mGBA"));
    activate("folder");
    activate("program");
    assert(launches == 1);
    activate("..");
    emulator_installed = 1;
    activate("test.gba");
    assert(launches == 2);
    return 0;
}
