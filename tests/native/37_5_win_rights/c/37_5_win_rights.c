#include <stdbool.h>
#if defined(_WIN32)
#include <windows.h>

#include <aclapi.h>
#include <sddl.h>
#include <string.h>

/* The names are ASCII, but for the directory of the user. */
static wchar_t *wide(const char *s, wchar_t *w) {
    MultiByteToWideChar(CP_UTF8, 0, s, -1, w, 1024);
    return w;
}

int c_set(const char *name, const char *rules, bool inherits) {
    wchar_t w[1024], r[1024];
    PSECURITY_DESCRIPTOR d;
    PACL list;
    BOOL there, by_default;
    if (!ConvertStringSecurityDescriptorToSecurityDescriptorW(wide(rules, r), SDDL_REVISION_1, &d,
                                                              NULL) ||
        !GetSecurityDescriptorDacl(d, &there, &list, &by_default)) {
        return (int)GetLastError();
    }
    SECURITY_INFORMATION what = DACL_SECURITY_INFORMATION |
                                (inherits ? UNPROTECTED_DACL_SECURITY_INFORMATION
                                          : PROTECTED_DACL_SECURITY_INFORMATION);
    DWORD e = SetNamedSecurityInfoW(wide(name, w), SE_FILE_OBJECT, what, NULL, NULL, list, NULL);
    LocalFree(d);
    return (int)e;
}

static wchar_t *rules_of(const char *name) {
    wchar_t w[1024], *s = NULL;
    PSECURITY_DESCRIPTOR d;
    if (GetNamedSecurityInfoW(wide(name, w), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, NULL, NULL,
                              NULL, NULL, &d) != 0) {
        return NULL;
    }
    ConvertSecurityDescriptorToStringSecurityDescriptorW(d, SDDL_REVISION_1,
                                                         DACL_SECURITY_INFORMATION, &s, NULL);
    LocalFree(d);
    return s;
}

int c_same(const char *a, const char *b) {
    wchar_t *x = rules_of(a), *y = rules_of(b);
    int r = x == NULL || y == NULL ? -1 : wcscmp(x, y) == 0;
    LocalFree(x);
    LocalFree(y);
    return r;
}
#else
int c_set(const char *name, const char *rules, bool inherits) {
    (void)name, (void)rules, (void)inherits;
    return 0;
}
int c_same(const char *a, const char *b) {
    (void)a, (void)b;
    return 2;
}
#endif
