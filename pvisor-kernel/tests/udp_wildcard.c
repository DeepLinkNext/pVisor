// SPDX-License-Identifier: MPL-2.0
#undef NDEBUG
#include <arpa/inet.h>
#include <assert.h>
#include <errno.h>
#include <poll.h>
#include <stdio.h>
#include <sys/socket.h>
#include <unistd.h>

static void check_order(int wildcard_first) {
    int first = socket(AF_INET, SOCK_DGRAM, 0);
    int second = socket(AF_INET, SOCK_DGRAM, 0);
    struct sockaddr_in addr = {.sin_family = AF_INET};
    addr.sin_addr.s_addr = htonl(wildcard_first ? INADDR_ANY : INADDR_LOOPBACK);
    socklen_t size = sizeof(addr);
    assert(bind(first, (struct sockaddr *)&addr, size) == 0);
    assert(getsockname(first, (struct sockaddr *)&addr, &size) == 0);
    assert(addr.sin_port && addr.sin_addr.s_addr ==
           htonl(wildcard_first ? INADDR_ANY : INADDR_LOOPBACK));
    addr.sin_addr.s_addr = htonl(wildcard_first ? INADDR_LOOPBACK : INADDR_ANY);
    assert(bind(second, (struct sockaddr *)&addr, size) == -1 && errno == EADDRINUSE);
    assert(close(first) == 0);
    assert(bind(second, (struct sockaddr *)&addr, size) == 0);
    assert(close(second) == 0);
}

static void exchange(int sender, int receiver, struct sockaddr_in *dst) {
    assert(sendto(sender, "x", 1, 0, (struct sockaddr *)dst, sizeof(*dst)) == 1);
    struct pollfd p = {.fd = receiver, .events = POLLIN};
    assert(poll(&p, 1, 2000) == 1 && (p.revents & POLLIN));
    char data;
    socklen_t size = sizeof(*dst);
    assert(recvfrom(receiver, &data, 1, MSG_DONTWAIT, (struct sockaddr *)dst, &size) == 1);
    assert(data == 'x' && dst->sin_addr.s_addr == htonl(INADDR_LOOPBACK));
}

int main(void) {
    check_order(0);
    check_order(1);
    int server = socket(AF_INET, SOCK_DGRAM, 0);
    int client = socket(AF_INET, SOCK_DGRAM, 0);
    struct sockaddr_in dst = {.sin_family = AF_INET};
    socklen_t size = sizeof(dst);
    assert(bind(server, (struct sockaddr *)&dst, size) == 0);
    assert(getsockname(server, (struct sockaddr *)&dst, &size) == 0);
    dst.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    exchange(client, server, &dst);
    exchange(server, client, &dst);
    int exact = socket(AF_INET, SOCK_DGRAM, 0);
    int yes = 1;
    assert(setsockopt(server, SOL_SOCKET, SO_REUSEADDR, &yes, sizeof(yes)) == 0);
    assert(setsockopt(exact, SOL_SOCKET, SO_REUSEADDR, &yes, sizeof(yes)) == 0);
    assert(bind(exact, (struct sockaddr *)&dst, size) == 0);
    exchange(client, exact, &dst);
    assert(close(exact) == 0);
    assert(close(server) == 0 && close(client) == 0);
    puts("UDP_WILDCARD_OK");
    return 0;
}
