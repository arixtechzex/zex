#if defined(_WIN32)
#include <windows.h>

#include <fcntl.h>
#include <stdbool.h>
#include <stdio.h>
#include <string.h>

/* As in runtime/zex_win.h, which programs don't see. */
int zx_w_open(const char *path, int how, int mode);
int zx_w_close(int fd);
long long zx_w_read(int fd, void *to, size_t n);

/* The program again, with the lines it has something to say about as its exit code. */
int c_start(void) {
    wchar_t self[4096], line[4200];
    GetModuleFileNameW(NULL, self, 4096);
    swprintf(line, 4200, L"\"%ls\" check", self);
    STARTUPINFOW s = {.cb = sizeof s};
    PROCESS_INFORMATION p;
    if (!CreateProcessW(self, line, NULL, NULL, FALSE, CREATE_NO_WINDOW, NULL, NULL, &s, &p)) {
        return -1;
    }
    DWORD code = 999;
    if (WaitForSingleObject(p.hProcess, 50000) != WAIT_OBJECT_0) {
        TerminateProcess(p.hProcess, 998);
        WaitForSingleObject(p.hProcess, INFINITE);
    }
    GetExitCodeProcess(p.hProcess, &code);
    CloseHandle(p.hThread);
    CloseHandle(p.hProcess);
    return (int)code;
}

static volatile LONG bad;
/* The first line that is wrong. */
static void check(bool ok, int line) {
    if (!ok) {
        InterlockedCompareExchange(&bad, line, 0);
    }
}
#define OK(x) check(x, __LINE__)

static HANDLE keys;
/* All at once: each call waits for the console, which takes long on a busy machine. */
static void type(const char *s) {
    INPUT_RECORD r[32] = {0};
    DWORD n = 0, k;
    for (; s[n] != '\0' && n < 32; n += 1) {
        r[n].EventType = KEY_EVENT;
        r[n].Event.KeyEvent.bKeyDown = TRUE;
        r[n].Event.KeyEvent.wRepeatCount = 1;
        r[n].Event.KeyEvent.uChar.UnicodeChar = (WCHAR)s[n];
    }
    OK(WriteConsoleInputW(keys, r, n, &k) && k == n);
}

/* Whether they end. Windows may wake only one of two readers for two lines typed at once, also
 * without this runtime; the other goes on with the next event, whatever it is. */
static bool ended(HANDLE *t, bool all) {
    for (int i = 0; i < 200; i += 1) {
        if (WaitForMultipleObjects(2, t, all, 100) != WAIT_TIMEOUT) {
            return true;
        }
        INPUT_RECORD r = {.EventType = FOCUS_EVENT};
        DWORD k;
        WriteConsoleInputW(keys, &r, 1, &k);
    }
    return false;
}

enum { LINES = 300 };
static volatile LONG seen[2];

/* Reads whole lines, a few bytes at a time, until one that says to stop. */
static DWORD WINAPI reads(void *fd) {
    char line[16];
    size_t n = 0;
    for (;;) {
        long long k = zx_w_read((int)(INT_PTR)fd, line + n, n + 3 < 8 ? 3 : 8 - n);
        OK(k > 0);
        if (k <= 0) {
            return 0;
        }
        n += (size_t)k;
        if (n < 8) {
            continue;
        }
        OK(line[7] == '\n');
        for (int i = 1; i < 7; i += 1) {
            OK(line[i] == line[0]);
        }
        if (line[0] == 'z') {
            return 0;
        }
        InterlockedIncrement(&seen[0]);
        n = 0;
    }
}

/* One file, two threads: nothing is lost or comes twice. */
static DWORD WINAPI takes(void *fd) {
    char some[5];
    for (;;) {
        long long k = zx_w_read((int)(INT_PTR)fd, some, sizeof some);
        OK(k > 0 && k <= (long long)sizeof some);
        for (long long i = 0; i < k; i += 1) {
            if (some[i] == 'x') {
                InterlockedIncrement(&seen[1]);
            } else if (some[i] == 'z') {
                return 0;
            } else {
                OK(some[i] == '\n');
            }
        }
        if (k <= 0) {
            return 0;
        }
    }
}

int c_check(void) {
    int a = zx_w_open("CONIN$", O_RDWR, 0), b = zx_w_open("CONIN$", O_RDWR, 0);
    OK(a > 2 && b > 2);
    keys = CreateFileW(L"CONIN$", GENERIC_READ | GENERIC_WRITE,
                       FILE_SHARE_READ | FILE_SHARE_WRITE, NULL, OPEN_EXISTING, 0, NULL);
    OK(keys != INVALID_HANDLE_VALUE);

    char got[32] = {0};
    type("abcdefgh\r");
    OK(zx_w_read(a, got, 3) == 3 && memcmp(got, "abc", 3) == 0);
    type("123\r");
    OK(zx_w_read(b, got, sizeof got) == 4 && memcmp(got, "123\n", 4) == 0);
    OK(zx_w_read(a, got, sizeof got) == 6 && memcmp(got, "defgh\n", 6) == 0);

    HANDLE t[2] = {CreateThread(NULL, 0, reads, (void *)(INT_PTR)a, 0, NULL),
                   CreateThread(NULL, 0, reads, (void *)(INT_PTR)b, 0, NULL)};
    for (int i = 0; i < LINES; i += 1) {
        char line[] = "aaaaaaa\r";
        memset(line, 'a' + i % 20, 7);
        type(line);
    }
    type("zzzzzzz\rzzzzzzz\r");
    OK(ended(t, true));
    OK(seen[0] == LINES);

    t[0] = CreateThread(NULL, 0, takes, (void *)(INT_PTR)a, 0, NULL);
    t[1] = CreateThread(NULL, 0, takes, (void *)(INT_PTR)a, 0, NULL);
    for (int i = 0; i < LINES; i += 1) {
        type("xxxxxxxxxxx\r");
    }
    type("z\r");
    OK(ended(t, false));
    type("z\r");
    OK(ended(t, true));
    OK(seen[1] == 11 * LINES);
    OK(zx_w_close(a) == 0 && zx_w_close(b) == 0);
    return bad;
}
#else
int c_start(void) { return 0; }
int c_check(void) { return 0; }
#endif
