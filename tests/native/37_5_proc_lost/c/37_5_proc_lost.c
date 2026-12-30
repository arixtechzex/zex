// What a program or a library of C in it may do to the programs that `std.proc`
// starts. `kill` takes the place of the one of the system, to say who gets it.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdint.h>
#include <sys/wait.h>
#include <unistd.h>

static int32_t killed;

int kill(pid_t pid, int sig) {
    (void)sig;
    killed = (int32_t)pid;
    return 0;
}

// The last number that `kill` got, and 0 again.
int32_t last_killed(void) {
    int32_t k = killed;
    killed = 0;
    return k;
}

void ignore_children(void) { signal(SIGCHLD, SIG_IGN); }

// Waits for a program in the place of `std.proc`.
int32_t steal(int32_t pid) {
    int s;
    pid_t r;
    do {
        r = waitpid(pid, &s, 0);
    } while (r < 0 && errno == EINTR);
    return r == pid;
}

// Stdin, stdout and stderr are closed, and come back.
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
