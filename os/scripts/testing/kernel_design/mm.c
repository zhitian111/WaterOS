#define _GNU_SOURCE
#include "check.h"
#include <stdint.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

/* A static ELF must preserve both the file-backed prefix and full BSS pages. */
static volatile unsigned char bss[3 * 4096];
static volatile unsigned int initialized = 0x11223344;

static void check_copy(unsigned char *p, size_t page) {
    int fds[2];
    const unsigned char bytes[] = {1, 2, 3, 4, 5, 6, 7, 8};
    unsigned char out[sizeof bytes] = {0};
    CHECK(pipe(fds) == 0);
    CHECK(write(fds[1], bytes, sizeof bytes) == sizeof bytes);
    CHECK(read(fds[0], p + page - 4, sizeof bytes) == sizeof bytes);
    CHECK(write(fds[1], p + page - 4, sizeof bytes) == sizeof bytes);
    CHECK(read(fds[0], out, sizeof out) == sizeof out);
    CHECK(memcmp(out, bytes, sizeof out) == 0);
    CHECK(mprotect(p + page, page, PROT_NONE) == 0);
    CHECK(write(fds[1], p + page, 1) == -1 && errno == EFAULT);
    CHECK(mprotect(p + page, page, PROT_READ | PROT_WRITE) == 0);
    CHECK(p[page] == 5);
    CHECK(close(fds[0]) == 0 && close(fds[1]) == 0);
}

static void check_fork(unsigned char *p, size_t page) {
    volatile unsigned char *shared = mmap(NULL, page, PROT_READ | PROT_WRITE,
                                           MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    CHECK(shared != MAP_FAILED);
    p[0] = 42;
    shared[0] = 17;
    pid_t child = fork();
    CHECK(child >= 0);
    if (child == 0) {
        CHECK(p[0] == 42 && shared[0] == 17);
        p[0] = 43;
        shared[0] = 18;
        CHECK(p[0] == 43);
        _exit(0);
    }
    int status;
    CHECK(waitpid(child, &status, 0) == child);
    CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 0);
    CHECK(p[0] == 42 && shared[0] == 18);
    CHECK(munmap((void *)shared, page) == 0);
}

int main(void) {
    const size_t page = (size_t)sysconf(_SC_PAGESIZE);
    CHECK(page == 4096 && initialized == 0x11223344);
    CHECK(bss[0] == 0 && bss[4096] == 0 && bss[sizeof bss - 1] == 0);
    uintptr_t brk = (uintptr_t)syscall(SYS_brk, 0);
    CHECK(brk != 0 && (uintptr_t)syscall(SYS_brk, 1) == brk);
    unsigned char *p = mmap(NULL, 3 * page, PROT_READ | PROT_WRITE,
                            MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    CHECK(p != MAP_FAILED);
    unsigned char resident[3];
    CHECK(mincore(p, 3 * page, resident) == 0 && !(resident[2] & 1));
    check_copy(p, page);
    check_fork(p, page);
    p[2 * page] = 99;
    CHECK(mincore(p, 3 * page, resident) == 0 && (resident[2] & 1));
    CHECK(madvise(p + 2 * page, page, MADV_DONTNEED) == 0);
    CHECK(p[2 * page] == 0);
    CHECK(munmap(p + page, page) == 0);
    CHECK(mincore(p, 3 * page, resident) == -1 && errno == ENOMEM);
    CHECK(munmap(p, page) == 0 && munmap(p + 2 * page, page) == 0);
    return 0;
}
