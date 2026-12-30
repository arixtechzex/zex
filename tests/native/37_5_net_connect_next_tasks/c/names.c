/* Names of hosts for this program alone: "two.test" has two addresses, which are two ports
 * of this machine, and everything else is a number. So no name is looked up. */
#include <arpa/inet.h>
#include <netdb.h>
#include <netinet/in.h>
#include <stdlib.h>
#include <string.h>

static int ports[2];

void two_ports(int first, int next) {
    ports[0] = first;
    ports[1] = next;
}

static struct addrinfo *one(in_addr_t ip, int port, struct addrinfo *next) {
    struct {
        struct addrinfo a;
        struct sockaddr_in at;
    } *p = calloc(1, sizeof *p);
    if (p == NULL) {
        abort();
    }
    p->at.sin_family = AF_INET;
    p->at.sin_addr.s_addr = ip;
    p->at.sin_port = htons((unsigned short)port);
    p->a.ai_family = AF_INET;
    p->a.ai_socktype = SOCK_STREAM;
    p->a.ai_addrlen = sizeof p->at;
    p->a.ai_addr = (struct sockaddr *)&p->at;
    p->a.ai_next = next;
    return &p->a;
}

int getaddrinfo(const char *host, const char *service, const struct addrinfo *want,
                struct addrinfo **list) {
    struct in_addr ip;
    if (host != NULL && inet_pton(AF_INET, host, &ip) == 1) {
        *list = one(ip.s_addr, atoi(service), NULL);
        return 0;
    }
    if (host == NULL || strcmp(host, "two.test") != 0 || (want->ai_flags & AI_NUMERICHOST) != 0) {
        return EAI_NONAME;
    }
    ip.s_addr = htonl(INADDR_LOOPBACK);
    *list = one(ip.s_addr, ports[0], one(ip.s_addr, ports[1], NULL));
    return 0;
}

void freeaddrinfo(struct addrinfo *list) {
    while (list != NULL) {
        struct addrinfo *next = list->ai_next;
        free(list);
        list = next;
    }
}
