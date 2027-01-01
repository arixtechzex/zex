#if defined(_WIN32)
#include <windows.h>

enum { ENDS = 4 };
static HANDLE ends[ENDS];

int c_serve(const char *name) {
    for (int i = 0; i < ENDS; i += 1) {
        ends[i] = CreateNamedPipeA(name, PIPE_ACCESS_DUPLEX, PIPE_TYPE_BYTE | PIPE_NOWAIT, ENDS,
                                   64, 64, 0, NULL);
        if (ends[i] == INVALID_HANDLE_VALUE) {
            return (int)GetLastError();
        }
    }
    return 0;
}

/* How far the pipe's server may go with the rights of whoever opened it: 0 if nobody did. */
static int level(HANDLE end) {
    char some[8];
    DWORD k;
    HANDLE t;
    SECURITY_IMPERSONATION_LEVEL l = SecurityAnonymous;
    ReadFile(end, some, sizeof some, &k, NULL);
    if (!ImpersonateNamedPipeClient(end)) {
        return 0;
    }
    BOOL ok = OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, TRUE, &t);
    RevertToSelf();
    if (!ok) {
        return -(int)GetLastError();
    }
    ok = GetTokenInformation(t, TokenImpersonationLevel, &l, sizeof l, &k);
    CloseHandle(t);
    return ok ? (int)l : -1;
}

/* Those that could act as us, and one more if nobody could be asked. */
int c_check(void) {
    int bad = 0, asked = 0;
    for (int i = 0; i < ENDS; i += 1) {
        int l = level(ends[i]);
        asked += l == SecurityIdentification;
        bad += l > SecurityIdentification || l < 0;
        CloseHandle(ends[i]);
    }
    return bad + (asked == 0 && bad == 0);
}
#else
int c_serve(const char *name) {
    (void)name;
    return 0;
}
int c_check(void) { return 0; }
#endif
