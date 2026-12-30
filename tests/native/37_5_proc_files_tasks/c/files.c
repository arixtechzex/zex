#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

/* The files that this program was given: looked at before anything else runs. */
static char given[4000];

__attribute__((constructor)) static void look(void) {
    for (int f = 0; f < 1024; f++) {
        if (fcntl(f, F_GETFD) >= 0) {
            size_t n = strlen(given);
            snprintf(given + n, sizeof given - n, n == 0 ? "%d" : " %d", f);
        }
    }
    /* Before the runtime opens any: this one has the number 3. */
    if (open("/dev/null", O_RDONLY) > 3) {
        dup2(0, 3);
    }
}

int three_is_plain(void) {
    int how = fcntl(3, F_GETFD);
    return how >= 0 && (how & FD_CLOEXEC) == 0;
}

const char *files_given(void) { return given; }

/* A file as much C code opens it: nothing says that another program is not to have it. */
int open_plainly(int at) {
    int f = open("/dev/null", O_RDONLY);
    if (at >= 0 && f >= 0) {
        int g = dup2(f, at);
        close(f);
        f = g;
    }
    return f >= 0 && (fcntl(f, F_GETFD) & FD_CLOEXEC) == 0;
}

/* The three streams are closed, and come back. */
static int kept[3];

void hide_streams(void) {
    for (int i = 0; i < 3; i++) {
        kept[i] = fcntl(i, F_DUPFD_CLOEXEC, 40);
    }
    for (int i = 0; i < 3; i++) {
        close(i);
    }
}

void show_streams(void) {
    for (int i = 0; i < 3; i++) {
        dup2(kept[i], i);
        close(kept[i]);
    }
}
