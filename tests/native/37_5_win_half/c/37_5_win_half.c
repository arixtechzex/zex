#if defined(_WIN32)
#include <windows.h>

#include <stdio.h>

/* Starts the program again with half a surrogate pair in an argument, in a variable and in the
 * name of its working directory. Returns its exit code.
 * With `mute` it says nothing on stderr. */
int c_again(const char *what, _Bool mute) {
    wchar_t self[4096], line[4200], dir[MAX_PATH + 40];
    GetModuleFileNameW(NULL, self, 4096);
    swprintf(line, 4200, L"\"%ls\" %hs a%lcb", self, what, 0xD83D);
    DWORD n = GetTempPathW(MAX_PATH, dir);
    swprintf(dir + n, 40, L"zex-half-%lu-%lc", GetCurrentProcessId(), 0xDE00);
    if (!CreateDirectoryW(dir, NULL)) {
        return -1;
    }
    SetEnvironmentVariableW(L"ZX_HALF", L"x\xD83Dy");
    SetEnvironmentVariableW(L"ZX_WHOLE", L"x\xD83D\xDE00y");
    STARTUPINFOW s = {.cb = sizeof s};
    if (mute) {
        s.dwFlags = STARTF_USESTDHANDLES;
        s.hStdOutput = GetStdHandle(STD_OUTPUT_HANDLE);
    }
    PROCESS_INFORMATION p;
    DWORD code = 999;
    if (CreateProcessW(self, line, NULL, NULL, TRUE, 0, NULL, dir, &s, &p)) {
        WaitForSingleObject(p.hProcess, INFINITE);
        GetExitCodeProcess(p.hProcess, &code);
        CloseHandle(p.hThread);
        CloseHandle(p.hProcess);
    }
    RemoveDirectoryW(dir);
    return (int)code;
}
#else
int c_again(const char *what, _Bool mute) {
    (void)what;
    return mute ? 101 : 0;
}
#endif
