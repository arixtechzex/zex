// Puts a terminal (a new pseudo-terminal) in the place of stderr, so that
// `cli.Progress` draws, and gives stderr back.
#define _GNU_SOURCE
#include <fcntl.h>
#include <stdint.h>
#include <stdlib.h>
#include <unistd.h>

static int kept = -1;
static int master = -1;

int32_t stderr_to_pty(void) {
    master = posix_openpt(O_RDWR | O_NOCTTY);
    if (master < 0 || grantpt(master) != 0 || unlockpt(master) != 0) {
        return 0;
    }
    const char *name = ptsname(master);
    if (name == NULL) {
        return 0;
    }
    int slave = open(name, O_RDWR | O_NOCTTY);
    if (slave < 0) {
        return 0;
    }
    kept = dup(2);
    dup2(slave, 2);
    close(slave);
    return isatty(2);
}

void stderr_back(void) {
    if (kept >= 0) {
        dup2(kept, 2);
        close(kept);
    }
    if (master >= 0) {
        close(master);
    }
}
