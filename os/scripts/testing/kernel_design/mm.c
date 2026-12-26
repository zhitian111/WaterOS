#define _GNU_SOURCE
#include "check.h"
#include <elf.h>
#include <fcntl.h>
#include <stdint.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

/* A static ELF must preserve both the file-backed prefix and full BSS pages. */
static volatile unsigned char bss[3 * 4096];
static volatile unsigned int initialized = 0x11223344;

/* Split our executable PT_LOAD after the first entry byte. Both pieces of
   that instruction must survive, and later pages must still fault correctly.
   Reuse a GNU_STACK slot in the temporary copy to avoid moving file data. */
static void check_shared_load_page(const char *self) {
    char path[] = "/tmp/mm-exec-XXXXXX";
    int src = open(self, O_RDONLY);
    int dst = mkstemp(path);
    CHECK(src >= 0 && dst >= 0);
    Elf64_Ehdr hdr;
    Elf64_Phdr ph[64];
    CHECK(pread(src, &hdr, sizeof hdr, 0) == sizeof hdr);
    CHECK(hdr.e_phentsize == sizeof ph[0] && hdr.e_phnum <= 64);
    size_t size = hdr.e_phnum * sizeof ph[0];
    CHECK(pread(src, ph, size, hdr.e_phoff) == (ssize_t)size);
    size_t entry = hdr.e_phnum, spare = hdr.e_phnum;
    for (size_t i = 0; i < hdr.e_phnum; ++i) {
        if (ph[i].p_type == PT_LOAD && hdr.e_entry >= ph[i].p_vaddr &&
            hdr.e_entry + 4 <= ph[i].p_vaddr + ph[i].p_filesz)
            entry = i;
        if (ph[i].p_type == PT_GNU_STACK)
            spare = i;
    }
    CHECK(entry < spare && spare < hdr.e_phnum && (hdr.e_entry & 4095) < 4095);
    memmove(&ph[entry + 1], &ph[entry], (spare - entry) * sizeof ph[0]);
    size_t prefix = hdr.e_entry + 1 - ph[entry].p_vaddr;
    ph[entry].p_memsz = ph[entry].p_filesz = prefix;
    Elf64_Phdr *rest = &ph[entry + 1];
    rest->p_vaddr += prefix;
    rest->p_paddr += prefix;
    rest->p_offset += prefix;
    rest->p_filesz -= prefix;
    rest->p_memsz -= prefix;

    /* Move the second segment to an aligned mirror of the file. Poison
       the former location of its first three bytes so that checking four
       contiguous file bytes at e_entry would now reject a valid image. */
    struct stat st;
    CHECK(fstat(src, &st) == 0);
    size_t align = rest->p_align > 4096 ? rest->p_align : 4096;
    off_t mirror = (st.st_size + align - 1) & ~(align - 1);
    off_t old = rest->p_offset;
    rest->p_offset += mirror;
    unsigned char buffer[16384];
    off_t pos = 0;
    ssize_t n;
    while ((n = read(src, buffer, sizeof buffer)) > 0) {
        CHECK(write(dst, buffer, n) == n);
        CHECK(pwrite(dst, buffer, n, mirror + pos) == n);
        pos += n;
    }
    CHECK(n == 0 && close(src) == 0);
    CHECK(pwrite(dst, ph, size, hdr.e_phoff) == (ssize_t)size);
    CHECK(pwrite(dst, ph, size, mirror + hdr.e_phoff) == (ssize_t)size);
    CHECK(pwrite(dst, "\xff\xff\xff", 3, old) == 3);
    CHECK(fchmod(dst, 0700) == 0 && close(dst) == 0);
    pid_t child = fork();
    CHECK(child >= 0);
    if (child == 0) {
        execl(path, path, "split-entry", (char *)NULL);
        _exit(99);
    }
    int status;
    CHECK(waitpid(child, &status, 0) == child && unlink(path) == 0);
    CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 0);
}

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

int main(int argc, char **argv) {
    const size_t page = (size_t)sysconf(_SC_PAGESIZE);
    CHECK(page == 4096 && initialized == 0x11223344);
    CHECK(bss[0] == 0 && bss[4096] == 0 && bss[sizeof bss - 1] == 0);
    if (argc == 2 && !strcmp(argv[1], "split-entry"))
        return 0;
    check_shared_load_page(argv[0]);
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
