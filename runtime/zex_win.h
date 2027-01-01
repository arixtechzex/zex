/* What the runtime needs on Windows in place of POSIX. Every C file of the runtime
 * includes this first; on other systems it is empty.
 *
 * The functions here that are named like one of POSIX take and return the same: -1 and
 * `errno` on an error, text in UTF-8, paths with `/` or `\`. The macros at the end give
 * them the usual names, so that code which is the same everywhere stays the same.
 *
 * A file is a small number, as elsewhere, for whatever it is: a file, a pipe, a console,
 * a socket. Neither the numbers of the C library nor a `SOCKET` is ever one of these. */
#ifndef ZEX_WIN_H
#define ZEX_WIN_H
#if defined(_WIN32)

#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#ifndef NOMINMAX
#define NOMINMAX
#endif
/* Windows 10. It has to be 2004 or later: before that `WSAPoll` doesn't report that a connection
 * was refused. What needs less says so where it is used. */
#undef _WIN32_WINNT
#define _WIN32_WINNT 0x0A00
/* `%zu` and `%lld` whatever the C library is. */
#undef __USE_MINGW_ANSI_STDIO
#define __USE_MINGW_ANSI_STDIO 1

#include <winsock2.h>
#include <ws2tcpip.h>
#include <windows.h>

/* Whatever declares one of the names at the end has to come before them. */
#include <errno.h>
#include <fcntl.h>
#include <io.h>
#include <pthread.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/types.h>
#include <time.h>
#include <unistd.h>

/* ------------------------------------------------------------- errors */

/* The numbers of Linux: `lib/` compares some. Up to 34 they are the same here anyway. So these
 * names don't fit what the C library or its threads return; ask Windows (`zx_w_fail`). */
#undef EWOULDBLOCK
#define EWOULDBLOCK EAGAIN
#undef EDEADLK
#define EDEADLK 35
#undef ENAMETOOLONG
#define ENAMETOOLONG 36
#undef ENOSYS
#define ENOSYS 38
#undef ENOTEMPTY
#define ENOTEMPTY 39
#undef ELOOP
#define ELOOP 40
#undef EPROTO
#define EPROTO 71
#undef EOVERFLOW
#define EOVERFLOW 75
#undef EILSEQ
#define EILSEQ 84
#undef ENOTSOCK
#define ENOTSOCK 88
#undef EDESTADDRREQ
#define EDESTADDRREQ 89
#undef EMSGSIZE
#define EMSGSIZE 90
#undef EPROTOTYPE
#define EPROTOTYPE 91
#undef ENOPROTOOPT
#define ENOPROTOOPT 92
#undef EPROTONOSUPPORT
#define EPROTONOSUPPORT 93
#undef ENOTSUP
#define ENOTSUP 95
#undef EOPNOTSUPP
#define EOPNOTSUPP 95
#undef EAFNOSUPPORT
#define EAFNOSUPPORT 97
#undef EADDRINUSE
#define EADDRINUSE 98
#undef EADDRNOTAVAIL
#define EADDRNOTAVAIL 99
#undef ENETDOWN
#define ENETDOWN 100
#undef ENETUNREACH
#define ENETUNREACH 101
#undef ENETRESET
#define ENETRESET 102
#undef ECONNABORTED
#define ECONNABORTED 103
#undef ECONNRESET
#define ECONNRESET 104
#undef ENOBUFS
#define ENOBUFS 105
#undef EISCONN
#define EISCONN 106
#undef ENOTCONN
#define ENOTCONN 107
#undef ETIMEDOUT
#define ETIMEDOUT 110
#undef ECONNREFUSED
#define ECONNREFUSED 111
#undef EHOSTUNREACH
#define EHOSTUNREACH 113
#undef EALREADY
#define EALREADY 114
#undef EINPROGRESS
#define EINPROGRESS 115
#undef ECANCELED
#define ECANCELED 125


/* The `errno` for an error of Windows or of Winsock; EIO for one we don't know. */
int zx_w_errno(DWORD e);
/* Sets `errno` from `GetLastError()`, or from `WSAGetLastError()`, and returns -1. */
int zx_w_fail(void);
int zx_w_fail_net(void);
/* The description of an `errno`, in the words of Linux: the C library here knows none of
 * those about connections. NULL: ask `strerror`. */
const char *zx_w_text(int e);

/* --------------------------------------------------------------- text */

/* UTF-16 in UTF-8; `to` has room for 3 bytes each. Half a surrogate pair, which a file name
 * may have, becomes 3 bytes that are not valid UTF-8, so that the caller sees that the name
 * is not a string. With U+FFFD it would get the name of another file. Returns the length. */
size_t zx_w_utf8(const wchar_t *s, size_t n, char *to);
/* Both return memory for `free`, or NULL with `errno`: ENOMEM, or EILSEQ for text that is not
 * UTF-8. */
wchar_t *zx_w_wide(const char *s);
char *zx_w_narrow(const wchar_t *s);
/* The same for a path: a long one, or one with a long working directory, becomes absolute and
 * gets the prefix that lifts the limit of 260 characters. */
wchar_t *zx_w_path(const char *path);
/* The arguments of the program, in UTF-8, ending with NULL. They are never freed. */
char **zx_w_args(int *n);

/* -------------------------------------------------------------- files */

enum { ZX_W_FILE = 1, ZX_W_DIR, ZX_W_PIPE, ZX_W_CONSOLE, ZX_W_SOCKET };
/* `flags`: every write goes to the end; a call that would wait fails with EAGAIN instead
 * (only a socket has this one). */
/* The last one: opened for overlapped calls. */
enum { ZX_W_APPEND = 1, ZX_W_NONBLOCK = 2, ZX_W_OVERLAPPED = 4 };
typedef struct zx_w_file {
    HANDLE h; /* A `SOCKET` too: `(SOCKET)f.h`. */
    int kind, flags;
    struct zx_w_typed *typed; /* Of a console: what is left of a line. */
} zx_w_file;

/* The lowest free number for `h`, which it takes over: on an error (EMFILE, ENOMEM) it is
 * closed. Numbers 0 to 2 are the standard streams and are there from the start. */
int zx_w_add(HANDLE h, int kind, int flags);
/* What `fd` stands for. False with EBADF. As elsewhere, whoever closes a number while another
 * thread uses it has made a mistake. */
bool zx_w_get(int fd, zx_w_file *f);
bool zx_w_set_flags(int fd, int flags);
/* The kind for a handle from somewhere else. */
int zx_w_kind(HANDLE h);

/* `how`: O_RDONLY, O_WRONLY, O_RDWR, O_CREAT, O_EXCL, O_TRUNC, O_APPEND. A directory opens too,
 * only to be asked about; reading it is EISDIR. Not inherited by other programs. */
int zx_w_open(const char *path, int how, int mode);
/* For every `CreateFileW` with a path from outside. Such a path may lead to a pipe, and then the
 * program at its other end could act as us; so it may only ask who we are. */
#define ZX_W_NOT_AS_US (SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION)
/* The same. If it makes the file, that has the rules of `own` from the start. */
int zx_w_open_own(const char *path, int how, int mode, SECURITY_ATTRIBUTES *own);
/* Rules by which only the user, the system and administrators come in, for `LocalFree`. Also for
 * what is made in a directory with them. NULL with `GetLastError()`. */
void *zx_w_only_us(void);
int zx_w_close(int fd);
/* The end of a pipe is 0, as elsewhere, and a pipe that nobody reads is EPIPE. Up to 1 GiB. */
ssize_t zx_w_read(int fd, void *to, size_t n);
/* Before a program starts that gets our standard input (zex_rt.c). */
void zx_in_shared(void);
ssize_t zx_w_write(int fd, const void *from, size_t n);

struct pollfd;
/* `poll`. A file, a directory and a console are always ready. A pipe is asked again and again, at
 * most every 10 ms: Windows has no way to wait for one that is shared with other programs. */
int zx_w_poll(struct pollfd *p, unsigned long n, int ms);

/* Locks for stdout and stderr, which a thread may take again, over those of the C library: that one
 * has no way to only try. C code that holds a stream itself is waited for even then. */
void zx_w_lock_file(FILE *f);
int zx_w_try_file(FILE *f);
void zx_w_unlock_file(FILE *f);
/* Bytes not written yet. */
size_t zx_w_pending(FILE *f);
/* A stream to collect text in, and what was written to it, for `free`. */
FILE *zx_w_notes(void);
char *zx_w_notes_end(FILE *f, size_t *len);

/* A stream of `stdio.h` failed because nobody reads the pipe any more. Call it right after. */
bool zx_w_pipe_gone(void);

char *zx_w_getcwd(char *to, size_t n);

/* --------------------------------------------------------- the system */

/* Winsock is started on the first call; false with `errno`. */
bool zx_w_net(void);
/* Random bytes. */
int zx_w_getentropy(void *to, size_t n);
/* Precise to about 1 ms; the one of the C library may take 15 ms longer. Never interrupted. */
int zx_w_nanosleep(const struct timespec *t, struct timespec *left);
/* Ends the program at once: `_exit` of the C library first asks every DLL. */
__attribute__((noreturn)) void zx_w_exit(int code);
/* The steady clock in ns. */
int64_t zx_w_steady(void);

/* ------------------------------------------------------------- names */

/* Only calls are replaced: a field or a variable may have such a name. */
#define open(path, how, mode) zx_w_open(path, how, mode)
#define close(fd) zx_w_close(fd)
#define read(fd, to, n) zx_w_read(fd, to, n)
#define write(fd, from, n) zx_w_write(fd, from, n)
#define poll(p, n, ms) zx_w_poll(p, n, ms)
#define getcwd(to, n) zx_w_getcwd(to, n)
#define getentropy(to, n) zx_w_getentropy(to, n)
#define nanosleep(t, left) zx_w_nanosleep(t, left)
#define strdup(s) _strdup(s)
#define _exit(code) zx_w_exit(code)

typedef unsigned long nfds_t;

#ifndef O_CLOEXEC
#define O_CLOEXEC 0
#endif
#ifndef STDERR_FILENO
#define STDERR_FILENO 2
#endif

#define flockfile(f) zx_w_lock_file(f)
#define ftrylockfile(f) zx_w_try_file(f)
#define funlockfile(f) zx_w_unlock_file(f)
#define __fpending(f) zx_w_pending(f)
#define putc_unlocked(c, f) _putc_nolock(c, f)

#endif
#endif
