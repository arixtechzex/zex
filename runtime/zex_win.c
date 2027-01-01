/* See zex_win.h. */
#define ZX_RUNTIME
#include "zex_win.h"

#if defined(_WIN32)

#include <io.h>
#include <sddl.h>
#include <stdlib.h>
#include <string.h>
#include <wchar.h>

/* This file calls the C library itself. */
#undef open
#undef close
#undef read
#undef write
#undef poll
#undef getcwd
#undef nanosleep
#undef getentropy

/* ------------------------------------------------------------- errors */

int zx_w_errno(DWORD e) {
    switch (e) {
    case ERROR_SUCCESS:
        return 0;
    case ERROR_FILE_NOT_FOUND:
    case ERROR_PATH_NOT_FOUND:
    case ERROR_INVALID_DRIVE:
    case ERROR_BAD_NETPATH:
    case ERROR_BAD_NET_NAME:
    case ERROR_INVALID_NAME:
    case ERROR_BAD_PATHNAME:
        return ENOENT;
    case ERROR_ACCESS_DENIED:
    case ERROR_LOCK_VIOLATION:
    case ERROR_CANNOT_MAKE:
    case ERROR_DELETE_PENDING:
    case ERROR_NETWORK_ACCESS_DENIED:
    case ERROR_USER_MAPPED_FILE:
    case WSAEACCES:
        return EACCES;
    case ERROR_PRIVILEGE_NOT_HELD:
        return EPERM;
    case ERROR_FILE_EXISTS:
    case ERROR_ALREADY_EXISTS:
        return EEXIST;
    case ERROR_DIR_NOT_EMPTY:
        return ENOTEMPTY;
    case ERROR_DIRECTORY:
        return ENOTDIR;
    case ERROR_DIRECTORY_NOT_SUPPORTED:
        return EISDIR;
    case ERROR_NOT_SAME_DEVICE:
        return EXDEV;
    case ERROR_TOO_MANY_OPEN_FILES:
    case WSAEMFILE:
        return EMFILE;
    case ERROR_NOT_ENOUGH_MEMORY:
    case ERROR_OUTOFMEMORY:
    case ERROR_COMMITMENT_LIMIT:
    case ERROR_NO_SYSTEM_RESOURCES:
    case ERROR_NOT_ENOUGH_QUOTA:
        return ENOMEM;
    case ERROR_INVALID_HANDLE:
    case WSAEBADF:
    case WSAENOTSOCK:
        return EBADF;
    case ERROR_WRITE_PROTECT:
        return EROFS;
    case ERROR_DISK_FULL:
    case ERROR_HANDLE_DISK_FULL:
        return ENOSPC;
    case ERROR_FILE_TOO_LARGE:
        return EFBIG;
    case ERROR_BROKEN_PIPE:
    case ERROR_NO_DATA:
    case ERROR_PIPE_NOT_CONNECTED:
    case WSAESHUTDOWN:
        return EPIPE;
    case ERROR_PIPE_BUSY:
    case ERROR_SHARING_VIOLATION:
        return EBUSY;
    case ERROR_FILENAME_EXCED_RANGE:
    case ERROR_BUFFER_OVERFLOW:
        return ENAMETOOLONG;
    case ERROR_CANT_RESOLVE_FILENAME:
        return ELOOP;
    case ERROR_NO_UNICODE_TRANSLATION:
        return EILSEQ;
    case ERROR_INVALID_PARAMETER:
    case ERROR_NEGATIVE_SEEK:
    case ERROR_NOT_A_REPARSE_POINT:
    case WSAEINVAL:
        return EINVAL;
    case ERROR_NOT_SUPPORTED:
    case ERROR_INVALID_FUNCTION:
    case ERROR_CALL_NOT_IMPLEMENTED:
        return ENOTSUP;
    case ERROR_BAD_EXE_FORMAT:
    case ERROR_EXE_MACHINE_TYPE_MISMATCH:
        return ENOEXEC;
    case ERROR_ELEVATION_REQUIRED:
        return EACCES;
    case ERROR_OPERATION_ABORTED:
    case WSAEINTR:
        return EINTR;
    case ERROR_SEM_TIMEOUT:
    case WAIT_TIMEOUT:
    case WSAETIMEDOUT:
        return ETIMEDOUT;
    case WSAEWOULDBLOCK:
        return EAGAIN;
    case WSAEINPROGRESS:
        return EINPROGRESS;
    case WSAEALREADY:
        return EALREADY;
    case WSAEDESTADDRREQ:
        return EDESTADDRREQ;
    case WSAEMSGSIZE:
        return EMSGSIZE;
    case WSAEPROTOTYPE:
        return EPROTOTYPE;
    case WSAENOPROTOOPT:
        return ENOPROTOOPT;
    case WSAEPROTONOSUPPORT:
    case WSAESOCKTNOSUPPORT:
        return EPROTONOSUPPORT;
    case WSAEOPNOTSUPP:
        return EOPNOTSUPP;
    case WSAEAFNOSUPPORT:
    case WSAEPFNOSUPPORT:
        return EAFNOSUPPORT;
    case WSAEADDRINUSE:
        return EADDRINUSE;
    case WSAEADDRNOTAVAIL:
        return EADDRNOTAVAIL;
    case WSAENETDOWN:
        return ENETDOWN;
    case WSAENETUNREACH:
    case ERROR_NETWORK_UNREACHABLE:
        return ENETUNREACH;
    case WSAENETRESET:
        return ENETRESET;
    case WSAECONNABORTED:
    case ERROR_CONNECTION_ABORTED:
        return ECONNABORTED;
    case WSAECONNRESET:
    case ERROR_NETNAME_DELETED:
        return ECONNRESET;
    case WSAENOBUFS:
        return ENOBUFS;
    case WSAEISCONN:
        return EISCONN;
    case WSAENOTCONN:
        return ENOTCONN;
    case WSAECONNREFUSED:
    case ERROR_CONNECTION_REFUSED:
    case ERROR_PORT_UNREACHABLE:
        return ECONNREFUSED;
    case WSAEHOSTDOWN:
    case WSAEHOSTUNREACH:
    case ERROR_HOST_UNREACHABLE:
        return EHOSTUNREACH;
    default:
        return EIO;
    }
}

int zx_w_fail(void) {
    errno = zx_w_errno(GetLastError());
    return -1;
}

int zx_w_fail_net(void) {
    errno = zx_w_errno((DWORD)WSAGetLastError());
    return -1;
}

const char *zx_w_text(int e) {
    switch (e) {
    case EADDRINUSE:
        return "Address already in use";
    case EADDRNOTAVAIL:
        return "Cannot assign requested address";
    case EAFNOSUPPORT:
        return "Address family not supported by protocol";
    case EAGAIN:
        return "Resource temporarily unavailable";
    case EBUSY:
        return "Device or resource busy";
    case EALREADY:
        return "Operation already in progress";
    case ECANCELED:
        return "Operation canceled";
    case ECONNABORTED:
        return "Software caused connection abort";
    case ECONNREFUSED:
        return "Connection refused";
    case ECONNRESET:
        return "Connection reset by peer";
    case EDEADLK:
        return "Resource deadlock avoided";
    case EDESTADDRREQ:
        return "Destination address required";
    case EHOSTUNREACH:
        return "No route to host";
    case EILSEQ:
        return "Invalid or incomplete multibyte or wide character";
    case EINPROGRESS:
        return "Operation now in progress";
    case EINTR:
        return "Interrupted system call";
    case EINVAL:
        return "Invalid argument";
    case EIO:
        return "Input/output error";
    case EISCONN:
        return "Transport endpoint is already connected";
    case ELOOP:
        return "Too many levels of symbolic links";
    case EMSGSIZE:
        return "Message too long";
    case ENAMETOOLONG:
        return "File name too long";
    case ENETDOWN:
        return "Network is down";
    case ENETRESET:
        return "Network dropped connection on reset";
    case ENETUNREACH:
        return "Network is unreachable";
    case ENOBUFS:
        return "No buffer space available";
    case ENOMEM:
        return "Cannot allocate memory";
    case ENOPROTOOPT:
        return "Protocol not available";
    case ENOSYS:
        return "Function not implemented";
    case ENOTCONN:
        return "Transport endpoint is not connected";
    case ENOTSUP:
        return "Operation not supported";
    case ENOTEMPTY:
        return "Directory not empty";
    case ENOTSOCK:
        return "Socket operation on non-socket";
    case EOVERFLOW:
        return "Value too large for defined data type";
    case EPROTO:
        return "Protocol error";
    case EPROTONOSUPPORT:
        return "Protocol not supported";
    case EPROTOTYPE:
        return "Protocol wrong type for socket";
    case ETIMEDOUT:
        return "Connection timed out";
    case EXDEV:
        return "Invalid cross-device link";
    default:
        return NULL;
    }
}

/* --------------------------------------------------------------- text */

wchar_t *zx_w_wide(const char *s) {
    int n = MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, s, -1, NULL, 0);
    if (n <= 0) {
        zx_w_fail();
        return NULL;
    }
    wchar_t *w = malloc((size_t)n * sizeof *w);
    if (w == NULL) {
        errno = ENOMEM;
        return NULL;
    }
    MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, s, -1, w, n);
    return w;
}

size_t zx_w_utf8(const wchar_t *s, size_t n, char *to) {
    size_t k = 0;
    for (size_t i = 0; i < n; i += 1) {
        uint32_t c = s[i];
        if (c >= 0xD800 && c < 0xDC00 && i + 1 < n && s[i + 1] >= 0xDC00 && s[i + 1] < 0xE000) {
            c = 0x10000 + ((c - 0xD800) << 10) + (s[i + 1] - 0xDC00U);
            i += 1;
            to[k++] = (char)(0xF0 | c >> 18);
            to[k++] = (char)(0x80 | (c >> 12 & 0x3F));
            to[k++] = (char)(0x80 | (c >> 6 & 0x3F));
            to[k++] = (char)(0x80 | (c & 0x3F));
        } else if (c >= 0x800) {
            to[k++] = (char)(0xE0 | c >> 12);
            to[k++] = (char)(0x80 | (c >> 6 & 0x3F));
            to[k++] = (char)(0x80 | (c & 0x3F));
        } else if (c >= 0x80) {
            to[k++] = (char)(0xC0 | c >> 6);
            to[k++] = (char)(0x80 | (c & 0x3F));
        } else {
            to[k++] = (char)c;
        }
    }
    to[k] = '\0';
    return k;
}

char *zx_w_narrow(const wchar_t *s) {
    size_t n = wcslen(s);
    char *t = malloc(n * 3 + 1);
    if (t == NULL) {
        errno = ENOMEM;
        return NULL;
    }
    zx_w_utf8(s, n, t);
    return t;
}

static bool is_cut(wchar_t c) { return c == L'/' || c == L'\\'; }

/* Whether a name in the path has more than the 255 units a disk takes, or the whole more than
 * the system does. It is asked here because the system calls that one time a missing file, one
 * time a bad name. A `:` ends a name too: what follows is a stream of the file. */
static bool is_too_long(const wchar_t *w) {
    size_t name = 0, n = 0;
    for (; w[n] != L'\0'; n += 1) {
        name = is_cut(w[n]) || w[n] == L':' ? 0 : name + 1;
        if (name > 255) {
            return true;
        }
    }
    return n > 32766;
}

/* Shorter than this a path works as it is: a directory may have 248 characters. */
#define SHORT_PATH 240

wchar_t *zx_w_path(const char *path) {
    if (path[0] == '\0') {
        errno = ENOENT;
        return NULL;
    }
    wchar_t *w = zx_w_wide(path);
    if (w == NULL) {
        return NULL;
    }
    if (is_too_long(w)) {
        free(w);
        errno = ENAMETOOLONG;
        return NULL;
    }
    /* `\\?\` and `\\.\` say that the path is taken as it is. */
    if (is_cut(w[0]) && is_cut(w[1]) && (w[2] == L'?' || w[2] == L'.') && is_cut(w[3])) {
        return w;
    }
    DWORD n = GetFullPathNameW(w, 0, NULL, NULL);
    if (n < SHORT_PATH) {
        return w;
    }
    /* `\\?\UNC` takes the place of the first `\` of `\\server\share`. */
    static const wchar_t disk[] = L"\\\\?\\", share[] = L"\\\\?\\UNC";
    const size_t room = sizeof share / sizeof *share - 1;
    wchar_t *whole = malloc((n + room) * sizeof *whole);
    if (whole == NULL) {
        free(w);
        errno = ENOMEM;
        return NULL;
    }
    DWORD k = GetFullPathNameW(w, n, whole + room, NULL);
    free(w);
    if (k == 0 || k >= n) {
        /* The working directory has changed meanwhile. */
        free(whole);
        errno = k == 0 ? zx_w_errno(GetLastError()) : ENAMETOOLONG;
        return NULL;
    }
    wchar_t *from = whole + room;
    if (is_cut(from[0]) && is_cut(from[1])) {
        memmove(whole + room, from + 1, k * sizeof *from);
        memcpy(whole, share, room * sizeof *share);
    } else {
        const size_t head = sizeof disk / sizeof *disk - 1;
        memmove(whole + head, from, (k + 1) * sizeof *from);
        memcpy(whole, disk, head * sizeof *disk);
    }
    return whole;
}

/* Splits the command line by the rules of Microsoft's C library: spaces and tabs separate,
 * `"` holds together, `\"` is a `"`, and backslashes only count in front of one. The name of the
 * program has no `\"`. The C library's own arguments aren't UTF-8. */
char **zx_w_args(int *n) {
    const wchar_t *s = GetCommandLineW();
    size_t len = wcslen(s);
    /* Each argument takes at least one character and what separates it. */
    char **all = malloc((len / 2 + 2) * sizeof *all);
    wchar_t *one = malloc((len + 1) * sizeof *one);
    int count = 0;
    while (all != NULL && one != NULL && *s != L'\0') {
        size_t k = 0;
        bool held = false;
        for (; *s != L'\0' && (held || (*s != L' ' && *s != L'\t')); s += 1) {
            size_t slashes = 0;
            while (count > 0 && s[slashes] == L'\\') {
                slashes += 1;
            }
            if (slashes > 0) {
                bool quote = s[slashes] == L'"';
                for (size_t i = 0; i < (quote ? slashes / 2 : slashes); i += 1) {
                    one[k++] = L'\\';
                }
                s += slashes - 1;
                if (quote && slashes % 2 == 1) {
                    one[k++] = L'"';
                    s += 1;
                }
            } else if (*s == L'"') {
                /* `""` inside is a `"`. */
                if (count > 0 && held && s[1] == L'"') {
                    one[k++] = L'"';
                    s += 1;
                } else {
                    held = !held;
                }
            } else {
                one[k++] = *s;
            }
        }
        one[k] = L'\0';
        all[count] = zx_w_narrow(one);
        if (all[count] == NULL) {
            free(all);
            all = NULL;
            break;
        }
        count += 1;
        while (*s == L' ' || *s == L'\t') {
            s += 1;
        }
    }
    if (all == NULL || one == NULL) {
        /* Not with fewer than it was given. */
        fputs("out of memory\n", stderr);
        zx_w_exit(1);
    }
    free(one);
    all[count] = NULL;
    *n = count;
    return all;
}

/* -------------------------------------------------------------- files */

/* The files by number. A block of them stays where it is once it is there, so that looking one up
 * takes no lock. */
enum { IN_BLOCK = 1024, BLOCKS = 1024 };
typedef struct slot {
    HANDLE h;
    /* The kind and the flags: 0 is a free number. */
    int32_t what;
    struct zx_w_typed *typed;
} slot;

/* What was typed and is still to be read from one open console: a whole line comes at once, and
 * somebody may ask for less. `at <= end <= sizeof kept` for whoever has the lock. */
struct zx_w_typed {
    SRWLOCK lock;
    size_t at, end;
    wchar_t half;
    char kept[3 * 512 + 4];
};
static struct zx_w_typed typed_in;

static slot first_block[IN_BLOCK];
static slot *blocks[BLOCKS] = {first_block};
static SRWLOCK files_lock = SRWLOCK_INIT;
/* No number below is free. Guarded by the lock. */
static int32_t lowest;

static slot *slot_of(int fd) {
    if (fd < 0 || fd >= IN_BLOCK * BLOCKS) {
        return NULL;
    }
    slot *b = __atomic_load_n(&blocks[fd / IN_BLOCK], __ATOMIC_ACQUIRE);
    return b != NULL ? &b[fd % IN_BLOCK] : NULL;
}

int zx_w_kind(HANDLE h) {
    switch (GetFileType(h)) {
    case FILE_TYPE_CHAR: {
        DWORD mode;
        /* `NUL` is of this type too, and is read and written like a file. */
        return GetConsoleMode(h, &mode) ? ZX_W_CONSOLE : ZX_W_FILE;
    }
    case FILE_TYPE_PIPE: {
        int type, size = sizeof type;
        /* A socket says it is a pipe, but knows nothing about one. Winsock takes a while to start,
         * so ask for it only then. */
        if (GetNamedPipeInfo(h, NULL, NULL, NULL, NULL) || !zx_w_net()) {
            return ZX_W_PIPE;
        }
        bool net = getsockopt((SOCKET)h, SOL_SOCKET, SO_TYPE, (char *)&type, &size) == 0;
        return net ? ZX_W_SOCKET : ZX_W_PIPE;
    }
    default: {
        FILE_STANDARD_INFO i;
        bool dir = GetFileInformationByHandleEx(h, FileStandardInfo, &i, sizeof i) && i.Directory;
        return dir ? ZX_W_DIR : ZX_W_FILE;
    }
    }
}

/* For stdout and stderr. */
static CRITICAL_SECTION stream_locks[2];

/* A standard stream may be a file that was opened for overlapped calls. Every ordinary read or
 * write of it fails, also those of the C library, so what a program prints would be lost. Then
 * it is opened again: it has no place in the file that others would share, so reading starts at
 * the start and writing goes to the end. If that can't be done, the stream stays as it is. */
static HANDLE plain_stream(int i, HANDLE h) {
    typedef LONG(WINAPI * nt_query)(HANDLE, void *, void *, ULONG, int);
    enum { MODE = 16, WAITS = 0x10 | 0x20 };
    HMODULE nt = GetModuleHandleW(L"ntdll.dll");
    nt_query query = (nt_query)(void *)GetProcAddress(nt, "NtQueryInformationFile");
    ULONG mode = 0;
    void *done[2];
    if (GetFileType(h) != FILE_TYPE_DISK || query == NULL ||
        query(h, done, &mode, sizeof mode, MODE) < 0 || (mode & WAITS) != 0) {
        return h;
    }
    HANDLE again = ReOpenFile(h, i == 0 ? GENERIC_READ : FILE_APPEND_DATA | FILE_READ_ATTRIBUTES,
                              FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, 0);
    if (again == INVALID_HANDLE_VALUE) {
        return h;
    }
    int fd = _open_osfhandle((intptr_t)again, _O_BINARY | (i == 0 ? _O_RDONLY : _O_APPEND));
    if (fd < 0) {
        CloseHandle(again);
        return h;
    }
    /* The number of the C library now stands for a copy of `again`. */
    bool taken = _dup2(fd, i) == 0;
    _close(fd);
    h = taken ? (HANDLE)_get_osfhandle(i) : h;
    if (taken) {
        SetStdHandle(i == 0 ? STD_INPUT_HANDLE : i == 1 ? STD_OUTPUT_HANDLE : STD_ERROR_HANDLE, h);
    }
    return h;
}

/* Before `main`, so that nobody gets the number of a standard stream. */
__attribute__((constructor)) static void standard_streams(void) {
    InitializeCriticalSection(&stream_locks[0]);
    InitializeCriticalSection(&stream_locks[1]);
    static const DWORD which[3] = {STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE};
    for (int i = 0; i < 3; i += 1) {
        HANDLE h = GetStdHandle(which[i]);
        if (h != NULL && h != INVALID_HANDLE_VALUE) {
            h = plain_stream(i, h);
            first_block[i] = (slot){h, zx_w_kind(h), i == 0 ? &typed_in : NULL};
        }
    }
    lowest = 3;
}

static void close_handle(HANDLE h, int kind) {
    if (kind == ZX_W_SOCKET) {
        closesocket((SOCKET)h);
    } else {
        CloseHandle(h);
    }
}

int zx_w_add(HANDLE h, int kind, int flags) {
    int e = EMFILE;
    /* All zeros is a free lock too. */
    struct zx_w_typed *typed = kind == ZX_W_CONSOLE ? calloc(1, sizeof *typed) : NULL;
    if (kind == ZX_W_CONSOLE && typed == NULL) {
        close_handle(h, kind);
        errno = ENOMEM;
        return -1;
    }
    AcquireSRWLockExclusive(&files_lock);
    for (int32_t fd = lowest; fd < IN_BLOCK * BLOCKS; fd += 1) {
        slot **b = &blocks[fd / IN_BLOCK];
        if (*b == NULL) {
            slot *fresh = calloc(IN_BLOCK, sizeof *fresh);
            if (fresh == NULL) {
                e = ENOMEM;
                break;
            }
            __atomic_store_n(b, fresh, __ATOMIC_RELEASE);
        }
        slot *s = &(*b)[fd % IN_BLOCK];
        if (s->what == 0) {
            s->h = h;
            s->typed = typed;
            __atomic_store_n(&s->what, kind | flags << 8, __ATOMIC_RELEASE);
            lowest = fd + 1;
            ReleaseSRWLockExclusive(&files_lock);
            return fd;
        }
    }
    ReleaseSRWLockExclusive(&files_lock);
    free(typed);
    close_handle(h, kind);
    errno = e;
    return -1;
}

bool zx_w_get(int fd, zx_w_file *f) {
    slot *s = slot_of(fd);
    int32_t what = s != NULL ? __atomic_load_n(&s->what, __ATOMIC_ACQUIRE) : 0;
    if (what == 0) {
        errno = EBADF;
        return false;
    }
    *f = (zx_w_file){s->h, what & 0xFF, what >> 8, s->typed};
    return true;
}

bool zx_w_set_flags(int fd, int flags) {
    zx_w_file f;
    if (!zx_w_get(fd, &f)) {
        return false;
    }
    if (f.kind == ZX_W_SOCKET) {
        u_long at_once = (flags & ZX_W_NONBLOCK) != 0;
        if (ioctlsocket((SOCKET)f.h, FIONBIO, &at_once) != 0) {
            zx_w_fail_net();
            return false;
        }
    }
    __atomic_store_n(&slot_of(fd)->what, f.kind | flags << 8, __ATOMIC_RELEASE);
    return true;
}

int zx_w_close(int fd) {
    slot *s = slot_of(fd);
    AcquireSRWLockExclusive(&files_lock);
    int32_t what = s != NULL ? s->what : 0;
    HANDLE h = what != 0 ? s->h : NULL;
    struct zx_w_typed *typed = what != 0 ? s->typed : NULL;
    if (what != 0) {
        __atomic_store_n(&s->what, 0, __ATOMIC_RELEASE);
        /* A new file never becomes a standard stream. */
        if (fd < lowest && fd > 2) {
            lowest = fd;
        }
    }
    ReleaseSRWLockExclusive(&files_lock);
    if (what == 0) {
        errno = EBADF;
        return -1;
    }
    /* The system still has those of the standard streams, and two of them may be one. */
    if (fd > 2) {
        free(typed);
        close_handle(h, what & 0xFF);
    }
    return 0;
}

/* Whether what is missing on the way to `path` is missing because a file is in its place, for
 * which Windows has no error of its own. Cuts `path` short. */
static bool below_file(wchar_t *path) {
    for (size_t n = wcslen(path); n > 0; n -= 1) {
        if (path[n - 1] == L'/' || path[n - 1] == L'\\') {
            path[n - 1] = L'\0';
            DWORD a = GetFileAttributesW(path);
            if (a != INVALID_FILE_ATTRIBUTES) {
                return (a & FILE_ATTRIBUTE_DIRECTORY) == 0;
            }
        }
    }
    return false;
}

void *zx_w_only_us(void) {
    PSECURITY_DESCRIPTOR d = NULL;
    ConvertStringSecurityDescriptorToSecurityDescriptorW(
        L"D:P(A;OICI;FA;;;OW)(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)", SDDL_REVISION_1, &d, NULL);
    return d;
}

int zx_w_open(const char *path, int how, int mode) {
    return zx_w_open_own(path, how, mode, NULL);
}

int zx_w_open_own(const char *path, int how, int mode, SECURITY_ATTRIBUTES *own) {
    wchar_t *w = zx_w_path(path);
    if (w == NULL) {
        return -1;
    }
    int rw = how & (O_RDONLY | O_WRONLY | O_RDWR);
    DWORD want = rw == O_RDONLY ? GENERIC_READ
                 : rw == O_WRONLY ? GENERIC_WRITE : GENERIC_READ | GENERIC_WRITE;
    if ((how & O_APPEND) != 0) {
        /* Without FILE_WRITE_DATA the system itself puts every write at the end. */
        want = (want & ~(DWORD)GENERIC_WRITE) | (FILE_GENERIC_WRITE & ~(DWORD)FILE_WRITE_DATA);
        if ((how & O_TRUNC) != 0) {
            want |= FILE_WRITE_DATA;
        }
    }
    bool create = (how & O_CREAT) != 0;
    DWORD make = create && (how & O_EXCL) != 0 ? CREATE_NEW
                 : create ? OPEN_ALWAYS : OPEN_EXISTING;
    /* Others may do with it what they can elsewhere: rename and delete it too. A new file never
     * comes to be where a link leads. */
    DWORD kind_of_new = create && (mode & 0200) == 0 ? FILE_ATTRIBUTE_READONLY
                                                     : FILE_ATTRIBUTE_NORMAL;
    HANDLE h = CreateFileW(w, want, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, own,
                           make, kind_of_new | FILE_FLAG_BACKUP_SEMANTICS | ZX_W_NOT_AS_US |
                                     (make == CREATE_NEW ? FILE_FLAG_OPEN_REPARSE_POINT : 0),
                           NULL);
    DWORD e = GetLastError();
    if (h == INVALID_HANDLE_VALUE) {
        /* To write to a directory is refused with the same error as a file without the right. */
        DWORD a = e == ERROR_ACCESS_DENIED ? GetFileAttributesW(w) : INVALID_FILE_ATTRIBUTES;
        bool dir = a != INVALID_FILE_ATTRIBUTES && (a & FILE_ATTRIBUTE_DIRECTORY) != 0;
        bool file = e == ERROR_PATH_NOT_FOUND && below_file(w);
        free(w);
        errno = dir ? EISDIR : file ? ENOTDIR : zx_w_errno(e);
        return -1;
    }
    free(w);
    int kind = zx_w_kind(h);
    if (kind == ZX_W_DIR && rw != O_RDONLY) {
        CloseHandle(h);
        errno = EISDIR;
        return -1;
    }
    /* Not CREATE_ALWAYS, which fails for a hidden file. `NUL` has no end to move. */
    if ((how & O_TRUNC) != 0 && GetFileType(h) == FILE_TYPE_DISK && !SetEndOfFile(h)) {
        zx_w_fail();
        CloseHandle(h);
        return -1;
    }
    return zx_w_add(h, kind, (how & O_APPEND) != 0 ? ZX_W_APPEND : 0);
}

/* More at once is an error in some places. */
#define MOST ((size_t)1 << 30)

/* From a console, whose bytes would be wrong for all that isn't ASCII. The caller has the lock. */
static ssize_t read_typed(HANDLE h, struct zx_w_typed *t, char *to, size_t n) {
    while (t->at == t->end) {
        wchar_t w[513];
        DWORD k = 0, had = t->half != 0;
        w[0] = t->half;
        t->half = 0;
        SetLastError(0);
        if (!ReadConsoleW(h, w + had, 512, &k, NULL)) {
            return zx_w_fail();
        }
        if (k == 0) {
            /* Ctrl+C, which ends the program unless somebody else handles it. */
            if (GetLastError() == ERROR_OPERATION_ABORTED) {
                continue;
            }
            return 0;
        }
        /* Ctrl+Z at the start of a line is the end. */
        if (w[had] == 0x1A) {
            return 0;
        }
        bool full = k == 512;
        k += had;
        /* What belongs together may come in two pieces. */
        if ((w[k - 1] >= 0xD800 && w[k - 1] < 0xDC00) || (full && w[k - 1] == L'\r')) {
            t->half = w[k -= 1];
        }
        int len = k == 0 ? 0 : WideCharToMultiByte(CP_UTF8, 0, w, (int)k, t->kept,
                                                   sizeof t->kept, NULL, NULL);
        /* Enter gives two characters, a file has one. */
        t->at = t->end = 0;
        for (int i = 0; i < len; i += 1) {
            if (t->kept[i] != '\r' || i + 1 == len || t->kept[i + 1] != '\n') {
                t->kept[t->end++] = t->kept[i];
            }
        }
    }
    size_t k = t->end - t->at < n ? t->end - t->at : n;
    memcpy(to, t->kept + t->at, k);
    t->at += k;
    return (ssize_t)k;
}

/* `CONIN$` is a console as well as standard input, and nothing keeps two threads from one file.
 * So each file has its own line, and its readers take turns, also while they wait for one. */
static ssize_t read_console(const zx_w_file *f, char *to, size_t n) {
    if (f->typed == NULL) {
        errno = EBADF; /* standard output */
        return -1;
    }
    AcquireSRWLockExclusive(&f->typed->lock);
    ssize_t k = read_typed(f->h, f->typed, to, n);
    ReleaseSRWLockExclusive(&f->typed->lock);
    return k;
}

/* From a pipe opened for overlapped calls: what is in it, without waiting. Only one side of
 * this program reads it, so what was there is still there. */
static BOOL read_there(HANDLE h, void *to, DWORD want, DWORD *k) {
    DWORD there = 0;
    if (!PeekNamedPipe(h, NULL, 0, NULL, &there, NULL)) {
        return FALSE;
    }
    if (there == 0) {
        SetLastError(ERROR_NO_DATA);
        return FALSE;
    }
    HANDLE done = CreateEventW(NULL, TRUE, FALSE, NULL);
    if (done == NULL) {
        return FALSE;
    }
    /* The lowest bit: no word of this to a port that the pipe belongs to. */
    OVERLAPPED o = {.hEvent = (HANDLE)((uintptr_t)done | 1)};
    BOOL ok = ReadFile(h, to, want, NULL, &o) || GetLastError() == ERROR_IO_PENDING;
    ok = ok && GetOverlappedResult(h, &o, k, TRUE);
    DWORD e = GetLastError();
    CloseHandle(done);
    SetLastError(e);
    return ok;
}

ssize_t zx_w_read(int fd, void *to, size_t n) {
    zx_w_file f;
    if (!zx_w_get(fd, &f)) {
        return -1;
    }
    DWORD want = (DWORD)(n < MOST ? n : MOST), k = 0;
    if (f.kind == ZX_W_DIR) {
        errno = EISDIR;
        return -1;
    }
    if (f.kind == ZX_W_SOCKET) {
        int r = recv((SOCKET)f.h, to, (int)want, 0);
        return r < 0 ? zx_w_fail_net() : r;
    }
    if (f.kind == ZX_W_CONSOLE) {
        return n == 0 ? 0 : read_console(&f, to, n);
    }
    if (n == 0) {
        return 0;
    }
    bool there = f.kind == ZX_W_PIPE && (f.flags & ZX_W_OVERLAPPED) != 0, ok;
    /* Somebody who writes nothing to a pipe has us read nothing. It isn't the end. */
    do {
        ok = there ? read_there(f.h, to, want, &k) : ReadFile(f.h, to, want, &k, NULL);
    } while (ok && k == 0 && f.kind == ZX_W_PIPE);
    if (!ok) {
        DWORD e = GetLastError();
        /* From a pipe with messages: the rest of this one comes next. */
        if (e == ERROR_MORE_DATA && k > 0) {
            return (ssize_t)k;
        }
        /* Nobody writes to the pipe any more. */
        if (e == ERROR_BROKEN_PIPE || e == ERROR_HANDLE_EOF || e == ERROR_PIPE_NOT_CONNECTED) {
            return 0;
        }
        if (there && e == ERROR_NO_DATA) {
            errno = EAGAIN;
            return -1;
        }
        return zx_w_fail();
    }
    return (ssize_t)k;
}

ssize_t zx_w_write(int fd, const void *from, size_t n) {
    zx_w_file f;
    if (!zx_w_get(fd, &f)) {
        return -1;
    }
    DWORD want = (DWORD)(n < MOST ? n : MOST), k = 0;
    if (f.kind == ZX_W_SOCKET) {
        int r = send((SOCKET)f.h, from, (int)want, 0);
        return r < 0 ? zx_w_fail_net() : r;
    }
    if (n == 0) {
        /* The other side of a pipe would take it for the end. */
        return 0;
    }
    /* This place is the end of the file, for the system too: nobody else writes there first. */
    OVERLAPPED end = {.Offset = 0xFFFFFFFF, .OffsetHigh = 0xFFFFFFFF};
    bool adds = f.kind == ZX_W_FILE && (f.flags & ZX_W_APPEND) != 0;
    return WriteFile(f.h, from, want, &k, adds ? &end : NULL) ? (ssize_t)k : zx_w_fail();
}

/* What `what` of a file that isn't a socket is ready now. */
static short ready_now(const zx_w_file *f, short what) {
    if (f->kind == ZX_W_FILE && (f->flags & ZX_W_NONBLOCK) != 0) {
        /* Something to wait for: an event, or a program that ends. */
        return WaitForSingleObject(f->h, 0) == WAIT_TIMEOUT ? 0 : what & (POLLIN | POLLOUT);
    }
    if (f->kind != ZX_W_PIPE || (what & POLLIN) == 0) {
        return what & (POLLIN | POLLOUT);
    }
    DWORD some = 0;
    if (!PeekNamedPipe(f->h, NULL, 0, NULL, &some, NULL)) {
        /* It is at its end, or it is the writing end, which can't be asked. */
        return GetLastError() == ERROR_ACCESS_DENIED ? (short)(what & POLLOUT) : POLLHUP;
    }
    return some > 0 ? POLLIN : 0;
}

int zx_w_poll(struct pollfd *p, unsigned long n, int ms) {
    enum { FEW = 8 };
    if (n > FEW) {
        errno = EINVAL;
        return -1;
    }
    zx_w_file f[FEW];
    WSAPOLLFD net[FEW];
    unsigned long nets = 0, others = 0, at[FEW];
    for (unsigned long i = 0; i < n; i += 1) {
        p[i].revents = 0;
        f[i].kind = 0;
        if ((int)p[i].fd < 0) {
            continue;
        }
        if (!zx_w_get((int)p[i].fd, &f[i])) {
            p[i].revents = POLLNVAL;
            return 1;
        }
        if (f[i].kind == ZX_W_SOCKET) {
            at[nets] = i;
            net[nets++] = (WSAPOLLFD){.fd = (SOCKET)f[i].h, .events = p[i].events};
        } else {
            others += 1;
        }
    }
    int64_t until = ms < 0 ? INT64_MAX : zx_w_steady() + (int64_t)ms * 1000000;
    for (int64_t pause = 100000;; pause = pause * 2 < 10000000 ? pause * 2 : 10000000) {
        int r = 0;
        for (unsigned long i = 0; i < n && others > 0; i += 1) {
            if (f[i].kind != 0 && f[i].kind != ZX_W_SOCKET) {
                p[i].revents = ready_now(&f[i], p[i].events);
                r += p[i].revents != 0;
            }
        }
        if (nets > 0) {
            int k = WSAPoll(net, nets, others == 0 ? ms : 0);
            if (k < 0) {
                return zx_w_fail_net();
            }
            for (unsigned long i = 0; i < nets; i += 1) {
                p[at[i]].revents = net[i].revents;
            }
            r += k;
        }
        int64_t now = zx_w_steady();
        if (r > 0 || now >= until || (others == 0 && nets > 0 && ms >= 0)) {
            return r;
        }
        int64_t left = until - now;
        int64_t t = left < pause ? left : pause;
        zx_w_nanosleep(&(struct timespec){.tv_nsec = (long)t}, NULL);
    }
}

static CRITICAL_SECTION *lock_of(FILE *f) { return &stream_locks[f == stderr]; }

void zx_w_lock_file(FILE *f) {
    EnterCriticalSection(lock_of(f));
    _lock_file(f);
}

int zx_w_try_file(FILE *f) {
    if (!TryEnterCriticalSection(lock_of(f))) {
        return 1;
    }
    _lock_file(f);
    return 0;
}

void zx_w_unlock_file(FILE *f) {
    _unlock_file(f);
    LeaveCriticalSection(lock_of(f));
}

size_t zx_w_pending(FILE *f) {
    bool writes = (f->_flag & (_IOWRT | _IORW)) != 0 && f->_base != NULL;
    return writes && f->_ptr > f->_base ? (size_t)(f->_ptr - f->_base) : 0;
}

/* A file that is gone when it is closed: the C library has no stream in memory. */
FILE *zx_w_notes(void) {
    wchar_t dir[MAX_PATH + 1], path[MAX_PATH + 1];
    if (GetTempPathW(MAX_PATH, dir) == 0 || GetTempFileNameW(dir, L"zex", 0, path) == 0) {
        return NULL;
    }
    HANDLE h = CreateFileW(path, GENERIC_READ | GENERIC_WRITE, FILE_SHARE_DELETE, NULL,
                           OPEN_EXISTING, FILE_ATTRIBUTE_TEMPORARY | FILE_FLAG_DELETE_ON_CLOSE,
                           NULL);
    if (h == INVALID_HANDLE_VALUE) {
        DeleteFileW(path);
        return NULL;
    }
    int fd = _open_osfhandle((intptr_t)h, _O_BINARY);
    FILE *f = fd >= 0 ? _fdopen(fd, "w+b") : NULL;
    if (f == NULL) {
        CloseHandle(h);
    }
    return f;
}

char *zx_w_notes_end(FILE *f, size_t *len) {
    long n = fseek(f, 0, SEEK_END) == 0 ? ftell(f) : 0;
    char *s = malloc((size_t)(n > 0 ? n : 0) + 1);
    rewind(f);
    *len = s != NULL && n > 0 ? fread(s, 1, (size_t)n, f) : 0;
    if (s != NULL) {
        s[*len] = '\0';
    }
    fclose(f);
    return s;
}

bool zx_w_pipe_gone(void) {
    int e = errno;
    /* The C library knows only one of the errors for this. */
    bool gone = e == EPIPE || (e == EINVAL && zx_w_errno(_doserrno) == EPIPE);
    errno = gone ? EPIPE : e;
    return gone;
}

char *zx_w_getcwd(char *to, size_t n) {
    DWORD room = GetCurrentDirectoryW(0, NULL);
    wchar_t *w = room != 0 ? malloc(room * sizeof *w) : NULL;
    if (w == NULL) {
        errno = ENOMEM;
        return NULL;
    }
    DWORD k = GetCurrentDirectoryW(room, w);
    char *s = k != 0 && k < room ? zx_w_narrow(w) : NULL;
    free(w);
    size_t len = s != NULL ? strlen(s) : 0;
    if (s == NULL || len >= n) {
        errno = s == NULL ? EIO : ERANGE;
        free(s);
        return NULL;
    }
    /* A program sees one kind of separator. */
    for (size_t i = 0; i <= len; i += 1) {
        to[i] = s[i] == '\\' ? '/' : s[i];
    }
    free(s);
    return to;
}

/* --------------------------------------------------------- the system */

static int net_error;

static BOOL CALLBACK net_start(INIT_ONCE *once, void *arg, void **out) {
    (void)once;
    (void)arg;
    (void)out;
    WSADATA d;
    net_error = WSAStartup(MAKEWORD(2, 2), &d);
    return TRUE;
}

bool zx_w_net(void) {
    static INIT_ONCE once = INIT_ONCE_STATIC_INIT;
    InitOnceExecuteOnce(&once, net_start, NULL, NULL);
    if (net_error != 0) {
        errno = zx_w_errno((DWORD)net_error);
        return false;
    }
    return true;
}

/* What `BCryptGenRandom` gives too. But programs that import that one take a `bcrypt.dll` which
 * lies beside them, in a directory of downloads for example, before the one of the system. */
int zx_w_getentropy(void *to, size_t n) {
    typedef BOOL(WINAPI * prng)(PBYTE, SIZE_T);
    static prng known;
    prng f = __atomic_load_n(&known, __ATOMIC_ACQUIRE);
    if (f == NULL) {
        HMODULE lib = LoadLibraryExW(L"bcryptprimitives.dll", NULL, LOAD_LIBRARY_SEARCH_SYSTEM32);
        f = lib != NULL ? (prng)(void *)GetProcAddress(lib, "ProcessPrng") : NULL;
        __atomic_store_n(&known, f, __ATOMIC_RELEASE);
    }
    if (f == NULL || !f(to, n)) {
        errno = EIO;
        return -1;
    }
    return 0;
}

void zx_w_exit(int code) {
    TerminateProcess(GetCurrentProcess(), (UINT)code);
    for (;;) {
        Sleep(INFINITE);
    }
}

/* For `lib/alloc`. The C library has no such function, and `free` doesn't take what this gives. */
void *aligned_alloc(size_t align, size_t n);
void zx_wide_free(void *p);
void *aligned_alloc(size_t align, size_t n) { return _aligned_malloc(n, align); }
void zx_wide_free(void *p) { _aligned_free(p); }

int64_t zx_w_steady(void) {
    static int64_t each;
    int64_t per = __atomic_load_n(&each, __ATOMIC_RELAXED);
    LARGE_INTEGER t;
    if (per == 0) {
        QueryPerformanceFrequency(&t);
        per = t.QuadPart;
        __atomic_store_n(&each, per, __ATOMIC_RELAXED);
    }
    QueryPerformanceCounter(&t);
    /* In two steps, as the product of all of it could be too large. */
    return t.QuadPart / per * 1000000000 + t.QuadPart % per * 1000000000 / per;
}

int zx_w_nanosleep(const struct timespec *t, struct timespec *left) {
    /* The longest that fits; the caller of more sleeps for 200 years. */
    int64_t ns = t->tv_sec > INT64_MAX / 1000000000 - 1
                     ? INT64_MAX : t->tv_nsec + (int64_t)t->tv_sec * 1000000000;
    /* This may be `t` too. */
    if (left != NULL) {
        *left = (struct timespec){0};
    }
    if (ns <= 0) {
        SwitchToThread();
        return 0;
    }
    /* A new timer each time: that takes a few microseconds. */
    HANDLE h = CreateWaitableTimerExW(NULL, NULL, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                                      TIMER_ALL_ACCESS);
    if (h != NULL) {
        LARGE_INTEGER due = {.QuadPart = -((ns - 1) / 100 + 1)};
        bool on = SetWaitableTimer(h, &due, 0, NULL, NULL, FALSE) != 0;
        bool slept = on && WaitForSingleObject(h, INFINITE) == WAIT_OBJECT_0;
        CloseHandle(h);
        if (slept) {
            return 0;
        }
    }
    /* Windows 10 before 1803 has no such timer. */
    for (int64_t ms = (ns - 1) / 1000000 + 1; ms > 0;) {
        DWORD k = ms < 1000000000 ? (DWORD)ms : 1000000000;
        Sleep(k);
        ms -= k;
    }
    return 0;
}

/* The C library keeps a list of the variables in the code page of the system, and `getenv`,
 * which std.env and the runtime use, looks there. So the list is replaced with one in UTF-8.
 * All of it is memory of the C library, which may change it as it always does. */
static char **utf8_environ(void) {
    wchar_t *all = GetEnvironmentStringsW();
    if (all == NULL) {
        return NULL;
    }
    size_t n = 0;
    for (const wchar_t *s = all; *s != L'\0'; s += wcslen(s) + 1) {
        n += 1;
    }
    char **list = calloc(n + 1, sizeof *list);
    size_t k = 0;
    for (const wchar_t *s = all; list != NULL && *s != L'\0'; s += wcslen(s) + 1) {
        /* cmd.exe keeps the working directory of each disk in variables like `=C:`. */
        if (*s == L'=') {
            continue;
        }
        list[k] = zx_w_narrow(s);
        if (list[k] == NULL) {
            while (k > 0) {
                free(list[--k]);
            }
            free(list);
            list = NULL;
            break;
        }
        k += 1;
    }
    FreeEnvironmentStringsW(all);
    return list;
}

/* Before `main`, so that nobody has read the other list yet. */
__attribute__((constructor)) static void take_environ(void) {
    char **list = utf8_environ();
    if (list != NULL) {
        _environ = list;
    }
}

#else
/* A C file with nothing in it isn't allowed. */
typedef int zx_not_windows;
#endif
