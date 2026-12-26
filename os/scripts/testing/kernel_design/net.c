#define _GNU_SOURCE
#include "check.h"
#include <arpa/inet.h>
#include <poll.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

/* QEMU user networking maps the guest gateway to the host's loopback interface. */
int main(int argc, char **argv) {
    CHECK(argc == 3);
    char *end;
    long port = strtol(argv[1], &end, 10);
    CHECK(*end == '\0' && port > 0 && port <= 65535);
    struct sockaddr_in host = {.sin_family = AF_INET, .sin_port = htons(port)};
    CHECK(inet_pton(AF_INET, "10.0.2.2", &host.sin_addr) == 1);
    char reply[64];
    size_t size = strlen(argv[2]);
    CHECK(size > 0 && size < sizeof(reply));
    int fd = socket(AF_INET, SOCK_DGRAM, 0);
    CHECK(fd >= 0);
    struct pollfd event = {.fd = fd, .events = POLLIN};
    /* Allow bounded retransmission while the interface resolves the gateway. */
    for (int attempt = 0; attempt < 4; ++attempt) {
        CHECK(sendto(fd, argv[2], size, 0, (struct sockaddr *)&host, sizeof(host)) == (ssize_t)size);
        int ready = poll(&event, 1, 2000);
        CHECK(ready >= 0);
        if (ready) break;
    }
    CHECK(event.revents & POLLIN);
    struct sockaddr_in peer = {0};
    socklen_t length = sizeof(peer);
    CHECK(recvfrom(fd, reply, sizeof(reply), MSG_DONTWAIT, (struct sockaddr *)&peer,
                   &length) == (ssize_t)size);
    CHECK(length == sizeof(peer) && peer.sin_family == AF_INET);
    CHECK(peer.sin_addr.s_addr == host.sin_addr.s_addr && peer.sin_port == host.sin_port);
    CHECK(memcmp(reply, argv[2], size) == 0);
    CHECK(connect(fd, (struct sockaddr *)&host, sizeof(host)) == 0);
    CHECK(write(fd, argv[2], size) == (ssize_t)size);
    /* Direct blocking read must progress even without a poll caller. */
    memset(reply, 0, sizeof(reply));
    CHECK(read(fd, reply, sizeof(reply)) == (ssize_t)size);
    CHECK(memcmp(reply, argv[2], size) == 0);
    struct iovec vec = {reply, sizeof(reply)};
    struct mmsghdr batch = {.msg_hdr = {.msg_iov = &vec, .msg_iovlen = 1}};
    struct timespec deadline = {.tv_nsec = 20000000};
    CHECK(recvmmsg(fd, &batch, 1, 0, &deadline) == 0);
    CHECK(write(fd, argv[2], size) == (ssize_t)size);
    memset(reply, 0, sizeof(reply));
    deadline = (struct timespec){.tv_sec = 2};
    CHECK(recvmmsg(fd, &batch, 1, 0, &deadline) == 1);
    CHECK(batch.msg_len == size && memcmp(reply, argv[2], size) == 0);
    CHECK(close(fd) == 0);
    return 0;
}
