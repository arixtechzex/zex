#if defined(_WIN32)
#include <winsock2.h>
#include <windows.h>

#include <errno.h>
#include <fcntl.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

/* As in runtime/zex_win.h, which programs don't see. */
enum { ZX_W_FILE = 1, ZX_W_DIR, ZX_W_PIPE, ZX_W_CONSOLE, ZX_W_SOCKET };
enum { ZX_W_APPEND = 1, ZX_W_NONBLOCK = 2, ZX_W_OVERLAPPED = 4 };
int zx_w_add(HANDLE h, int kind, int flags);
int zx_w_open(const char *path, int how, int mode);
int zx_w_close(int fd);
long long zx_w_read(int fd, void *to, size_t n);
long long zx_w_write(int fd, const void *from, size_t n);
int zx_w_poll(WSAPOLLFD *p, unsigned long n, int ms);
bool zx_w_net(void);

static int bad;
static void check(bool ok, int line) {
    if (!ok) {
        printf("line %d of the C file\n", line);
        bad += 1;
    }
}
#define OK(x) check(x, __LINE__)

/* Two that add to one file, which the second one emptied. */
static void adds(const char *path) {
    int how = O_WRONLY | O_CREAT | O_TRUNC | O_APPEND;
    int a = zx_w_open(path, how, 0644);
    int b = zx_w_open(path, how, 0644);
    OK(a > 2 && b > 2);
    for (int i = 0; i < 100; i += 1) {
        OK(zx_w_write(a, "aaaa\n", 5) == 5);
        OK(zx_w_write(b, "bbbb\n", 5) == 5);
    }
    OK(zx_w_write(a, "", 0) == 0);
    zx_w_close(a);
    zx_w_close(b);
    static char all[2000];
    int r = zx_w_open(path, O_RDONLY, 0);
    OK(zx_w_read(r, all, sizeof all) == 1000);
    OK(memcmp(all + 990, "aaaa\nbbbb\n", 10) == 0);
    OK(zx_w_read(r, all, 9) == 0);
    zx_w_close(r);
    OK(zx_w_open(path, O_WRONLY | O_CREAT | O_EXCL, 0600) < 0);
}

static DWORD WINAPI late(void *p) {
    HANDLE h = p;
    DWORD k;
    Sleep(20);
    /* Nothing: that isn't the end. */
    WriteFile(h, "", 0, &k, NULL);
    Sleep(20);
    WriteFile(h, "xy", 2, &k, NULL);
    return 0;
}

static void pipes(void) {
    HANDLE from, to;
    OK(CreatePipe(&from, &to, NULL, 0));
    int in = zx_w_add(from, ZX_W_PIPE, 0);
    int out = zx_w_add(to, ZX_W_PIPE, 0);
    char b[9];
    OK(zx_w_write(out, "", 0) == 0);
    HANDLE t = CreateThread(NULL, 0, late, to, 0, NULL);
    OK(zx_w_read(in, b, sizeof b) == 2 && b[0] == 'x');
    WaitForSingleObject(t, INFINITE);
    CloseHandle(t);
    zx_w_close(out);
    OK(zx_w_read(in, b, sizeof b) == 0);
    zx_w_close(in);
}

static void waits(void) {
    HANDLE h = CreateEventW(NULL, TRUE, FALSE, NULL);
    int e = zx_w_add(h, ZX_W_FILE, ZX_W_NONBLOCK);
    WSAPOLLFD p = {.fd = (SOCKET)e, .events = POLLIN};
    OK(zx_w_poll(&p, 1, 0) == 0);
    OK(zx_w_poll(&p, 1, 20) == 0);
    SetEvent(h);
    OK(zx_w_poll(&p, 1, -1) == 1);
    zx_w_close(e);
}

/* A socket that was accepted isn't passed on to programs that we start. */
static void inherits(void) {
    OK(zx_w_net());
    SOCKET l = WSASocketW(AF_INET, SOCK_STREAM, 0, NULL, 0,
                          WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT);
    struct sockaddr_in at = {.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    int n = sizeof at;
    OK(bind(l, (struct sockaddr *)&at, n) == 0 && listen(l, 1) == 0);
    OK(getsockname(l, (struct sockaddr *)&at, &n) == 0);
    SOCKET c = WSASocketW(AF_INET, SOCK_STREAM, 0, NULL, 0, WSA_FLAG_NO_HANDLE_INHERIT);
    OK(connect(c, (struct sockaddr *)&at, sizeof at) == 0);
    SOCKET s = accept(l, NULL, NULL);
    DWORD flags = HANDLE_FLAG_INHERIT;
    OK(s != INVALID_SOCKET && GetHandleInformation((HANDLE)s, &flags));
    OK((flags & HANDLE_FLAG_INHERIT) == 0);
    closesocket(s);
    closesocket(c);
    closesocket(l);
}

int c_check(const char *path) {
    adds(path);
    pipes();
    waits();
    inherits();
    return bad;
}
#else
int c_check(const char *path) {
    (void)path;
    return 0;
}
#endif
