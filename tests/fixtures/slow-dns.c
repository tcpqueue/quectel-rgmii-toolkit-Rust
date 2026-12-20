#define _GNU_SOURCE
#include <dlfcn.h>
#include <string.h>
#include <netdb.h>
#include <stdlib.h>
#include <unistd.h>
#include <stdio.h>
int getaddrinfo(const char *node, const char *service, const struct addrinfo *hints, struct addrinfo **res) {
    static int first = 1;
    fprintf(stderr, "DNS start: %s\n", node);
    if (getenv("TEST_DNS_ONCE") && !strcmp(node, "outage.invalid") && first) {
        first = 0;
        int (*lookup)(const char *, const char *, const struct addrinfo *, struct addrinfo **) =
            dlsym(RTLD_NEXT, "getaddrinfo");
        return lookup("127.0.0.1", service, hints, res);
    }
    const char *delay = getenv("TEST_DNS_DELAY");
    sleep(delay ? atoi(delay) : 0);
    return EAI_AGAIN;
}
