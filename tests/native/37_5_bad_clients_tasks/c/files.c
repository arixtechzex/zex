/* The files that this program has open, each with what it is: "4 kqueue, 7 socket". */
#define _GNU_SOURCE
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#if defined(__APPLE__)
#include <libproc.h>
#else
#include <dirent.h>
#endif

static void add(char *to, size_t size, int fd, const char *what) {
    size_t n = strlen(to);
    snprintf(to + n, size - n, "%s%d %s", n == 0 ? "" : ", ", fd, what);
}

/* False when the system does not tell. It opens nothing that is in the list. */
int files_open(char *to, size_t size) {
    to[0] = '\0';
#if defined(__APPLE__)
    struct proc_fdinfo all[1024];
    int n = proc_pidinfo(getpid(), PROC_PIDLISTFDS, 0, all, sizeof all);
    if (n <= 0 || n == (int)sizeof all) {
        return 0;
    }
    for (int i = 0; i < n / (int)sizeof all[0]; i++) {
        char other[32];
        uint32_t t = all[i].proc_fdtype;
        snprintf(other, sizeof other, "of kind %u", (unsigned)t);
        add(to, size, all[i].proc_fd,
            t == PROX_FDTYPE_VNODE    ? "file"
            : t == PROX_FDTYPE_SOCKET ? "socket"
            : t == PROX_FDTYPE_KQUEUE ? "kqueue"
            : t == PROX_FDTYPE_PIPE   ? "pipe"
                                      : other);
    }
#else
    DIR *d = opendir("/proc/self/fd");
    if (d == NULL) {
        return 0;
    }
    for (struct dirent *e; (e = readdir(d)) != NULL;) {
        int fd = atoi(e->d_name);
        char is[200];
        ssize_t k = e->d_name[0] == '.' || fd == dirfd(d)
                        ? -1
                        : readlinkat(dirfd(d), e->d_name, is, sizeof is - 1);
        if (k < 0) {
            continue;
        }
        is[k] = '\0';
        add(to, size, fd,
            strncmp(is, "socket:", 7) == 0                ? "socket"
            : strncmp(is, "pipe:", 5) == 0                ? "pipe"
            : strcmp(is, "anon_inode:[eventpoll]") == 0   ? "epoll"
            : strcmp(is, "anon_inode:[eventfd]") == 0     ? "eventfd"
            : strncmp(is, "anon_inode:", 11) == 0         ? "of another kind"
                                                          : "file");
    }
    closedir(d);
#endif
    return strlen(to) + 1 < size;
}
