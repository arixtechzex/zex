#define _GNU_SOURCE
#include <signal.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

static pid_t copies[32];
static int made;

/* Makes up to `n` copies of this process, a little apart from each other. A copy only
 * sleeps, and ends by itself when nobody ends it; it starts nothing. */
int makes_copies(int n) {
    for (int i = 0; i < n && made < 32; i += 1) {
        pid_t p = fork();
        if (p == 0) {
            /* Who reads what this program writes must not wait for a copy. */
            close(0);
            close(1);
            close(2);
            sleep(30);
            _exit(0);
        }
        if (p < 0) {
            break;
        }
        copies[made] = p;
        made += 1;
        usleep(700);
    }
    return made;
}

/* Only those that were made here, by their numbers. */
void ends_copies(void) {
    for (; made > 0; made -= 1) {
        kill(copies[made - 1], SIGKILL);
        waitpid(copies[made - 1], 0, 0);
    }
}
