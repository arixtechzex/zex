#if defined(_WIN32)
#include <windows.h>

#include <sddl.h>
#include <stdbool.h>
#include <stdio.h>
#include <string.h>

/* What the open files of this program that have no name any more let others do: how many there
 * are times 100, and those with a right that isn't for us, the system or administrators. */
int c_look(void) {
    int found = 0, bad = 0;
    for (uintptr_t v = 4; v < 4096; v += 4) {
        HANDLE h = (HANDLE)v;
        FILE_STANDARD_INFO i;
        DWORD how;
        if (!GetHandleInformation(h, &how) || GetFileType(h) != FILE_TYPE_DISK ||
            !GetFileInformationByHandleEx(h, FileStandardInfo, &i, sizeof i) ||
            (!i.DeletePending && i.NumberOfLinks != 0)) {
            continue;
        }
        found += 1;
        _Alignas(8) char d[4096];
        DWORD n;
        char *s;
        if (!GetKernelObjectSecurity(h, DACL_SECURITY_INFORMATION, d, sizeof d, &n)) {
            fprintf(stderr, "error %lu\n", GetLastError());
            bad += 1;
            continue;
        }
        ConvertSecurityDescriptorToStringSecurityDescriptorA(d, SDDL_REVISION_1,
                                                             DACL_SECURITY_INFORMATION, &s, &n);
        bool ok = strncmp(s, "D:P(", 4) == 0;
        for (const char *at = s; (at = strstr(at, ";;;")) != NULL; at += 3) {
            ok = ok && (strncmp(at + 3, "OW)", 3) == 0 || strncmp(at + 3, "SY)", 3) == 0 ||
                        strncmp(at + 3, "BA)", 3) == 0);
        }
        if (!ok) {
            fprintf(stderr, "%s\n", s);
            bad += 1;
        }
        LocalFree(s);
    }
    return found * 100 + bad;
}
#else
int c_look(void) { return 100; }
#endif
