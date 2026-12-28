/* Feed the package's patched drivers through their Linux event/ioctl boundary. */
#define _GNU_SOURCE 1
#include <assert.h>
#include <sys/ioctl.h>

static int record_ioctl(int fd, unsigned long op, ...);
#define ioctl record_ioctl
#include "scr_fb.c"
#undef ioctl
#include "kbd_wateros_evdev.c"

static int flushes;
static struct wos_fb_rect region;

static int record_ioctl(int fd, unsigned long op, ...) {
    assert(op == _IOW('W', 1, struct wos_fb_rect));
    va_list args;
    va_start(args, op);
    region = *va_arg(args, struct wos_fb_rect *);
    va_end(args);
    ++flushes;
    return 0;
}

int GdError(const char *format, ...) {
    assert(!"unexpected driver error");
    return -1;
}

static void check_present(void) {
    SCREENDEVICE screen = {.xres = 80, .yres = 50};
    fb_update(&screen, -3, 10, 8, 5);
    fb_update(&screen, 20, 30, 10, 40);
    fb_update(&screen, 81, 0, 1, 1);
    assert(flushes == 0);
    fb_preselect(&screen);
    assert(flushes == 1);
    assert(region.x == 0 && region.y == 10);
    assert(region.width == 30 && region.height == 40);
    fb_preselect(&screen);
    assert(flushes == 1);
}

static void send_event(int fd, int type, int code, int value) {
    struct input_event event = {.type = type, .code = code, .value = value};
    assert(write(fd, &event, sizeof(event)) == sizeof(event));
}

static void check_key(int fd, int code, int value, MWKEY expected) {
    send_event(fd, EV_KEY, code, value);
    MWKEY key;
    MWKEYMOD mods;
    MWSCANCODE scan;
    assert(kbddev.Read(&key, &mods, &scan) == (value ? KBD_KEYPRESS : KBD_KEYRELEASE));
    assert(scan == code && key == expected);
}

static void check_keyboard(void) {
    int fds[2];
    assert(pipe(fds) == 0);
    keyboard_fd = fds[0];
    assert(fcntl(keyboard_fd, F_SETFL, O_NONBLOCK) == 0);
    const int codes[] = {
        KEY_A, KEY_B, KEY_C, KEY_D, KEY_E, KEY_F, KEY_G, KEY_H, KEY_I, KEY_J,
        KEY_K, KEY_L, KEY_M, KEY_N, KEY_O, KEY_P, KEY_Q, KEY_R, KEY_S, KEY_T,
        KEY_U, KEY_V, KEY_W, KEY_X, KEY_Y, KEY_Z
    };
    for (size_t i = 0; i < sizeof(codes) / sizeof(codes[0]); ++i)
        check_key(fds[1], codes[i], 1, 'a' + i);
    check_key(fds[1], KEY_A, 0, 'a');
    check_key(fds[1], KEY_LEFTSHIFT, 1, MWKEY_LSHIFT);
    check_key(fds[1], KEY_Q, 1, 'Q');
    check_key(fds[1], KEY_CAPSLOCK, 1, MWKEY_CAPSLOCK);
    check_key(fds[1], KEY_CAPSLOCK, 2, MWKEY_CAPSLOCK);
    check_key(fds[1], KEY_Q, 1, 'q');
    send_event(fds[1], EV_SYN, SYN_DROPPED, 0);
    check_key(fds[1], KEY_Q, 1, 'Q');
    close(fds[0]);
    close(fds[1]);
}

int main(void) {
    check_keyboard();
    check_present();
    return 0;
}
