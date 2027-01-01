#if defined(_WIN32)
#include <windows.h>

#include <stdio.h>

static HANDLE file(const wchar_t *dir, const wchar_t *name, DWORD want, DWORD how) {
    wchar_t path[MAX_PATH + 40];
    SECURITY_ATTRIBUTES goes_on = {.nLength = sizeof goes_on, .bInheritHandle = TRUE};
    swprintf(path, MAX_PATH + 40, L"%ls\\%ls", dir, name);
    return CreateFileW(path, want, FILE_SHARE_READ | FILE_SHARE_WRITE, &goes_on, how,
                       FILE_FLAG_OVERLAPPED, NULL);
}

/* Starts the program again with `in`, `out` and `err` of the directory in `ZX_DIR` as its standard
 * streams, all opened for overlapped calls. Returns its exit code. */
int c_again(void) {
    wchar_t self[4096], line[4200], dir[MAX_PATH];
    GetModuleFileNameW(NULL, self, 4096);
    swprintf(line, 4200, L"\"%ls\" again", self);
    GetEnvironmentVariableW(L"ZX_DIR", dir, MAX_PATH);
    STARTUPINFOW s = {.cb = sizeof s,
                      .dwFlags = STARTF_USESTDHANDLES,
                      .hStdInput = file(dir, L"in", GENERIC_READ, OPEN_EXISTING),
                      .hStdOutput = file(dir, L"out", GENERIC_WRITE, CREATE_ALWAYS),
                      .hStdError = file(dir, L"err", GENERIC_WRITE, CREATE_ALWAYS)};
    PROCESS_INFORMATION p;
    DWORD code = 999;
    if (CreateProcessW(self, line, NULL, NULL, TRUE, 0, NULL, NULL, &s, &p)) {
        WaitForSingleObject(p.hProcess, INFINITE);
        GetExitCodeProcess(p.hProcess, &code);
        CloseHandle(p.hThread);
        CloseHandle(p.hProcess);
    }
    CloseHandle(s.hStdInput);
    CloseHandle(s.hStdOutput);
    CloseHandle(s.hStdError);
    return (int)code;
}
#else
int c_again(void) { return 0; }
#endif
