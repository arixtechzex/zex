/* Files, directories and programs on Windows: the functions of zex_os.c, which says what
 * they do. An error is returned as a negative `errno`.
 *
 * As there, whatever asks the disk goes through `zx_away`, and whatever waits for something
 * else suspends by itself. Programs get paths with `/`, whatever the system says. */
#define ZX_RUNTIME
#include "zex_win.h"

#include "zex_ctx.h"
#include "zex_rt.h"

#include <winternl.h>

#include <stdlib.h>
#include <string.h>
#include <wchar.h>

/* A call with its arguments, for `zx_away`. */
typedef struct call {
    const char *path, *other;
    int32_t file, how;
    uint32_t mode;
    bool of_link;
    int64_t *to;
    uint8_t *at;
    size_t n;
    int64_t r;
    void *p;
} call;

#define AWAY(name, ...)                                                                            \
    call c = {__VA_ARGS__};                                                                        \
    zx_away(name##_now, &c)

/* What another program or thread may do meanwhile: everything, as elsewhere. */
#define SHARE_ALL (FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
/* Opens a directory too, and a link itself instead of what it points to. */
#define THE_LINK (FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)

/* The `errno` for the last error of Windows, never 0. */
static int last_error(void) {
    int e = zx_w_errno(GetLastError());
    return e != 0 ? e : EIO;
}

static void close_handle(HANDLE h) {
    if (h != NULL && h != INVALID_HANDLE_VALUE) {
        CloseHandle(h);
    }
}

/* --------------------------------------------------------------- text */

/* UTF-16 as UTF-8 in new memory; NULL: there is none. */
static char *utf8_of(const wchar_t *s) {
    size_t n = wcslen(s);
    char *t = malloc(n * 3 + 1);
    if (t != NULL) {
        zx_w_utf8(s, n, t);
    }
    return t;
}

/* A path from the system in the form that a program sees. Writes at most `n` bytes to `to` and
 * returns the length. */
static ptrdiff_t give_path(const wchar_t *w, uint8_t *to, size_t n) {
    const wchar_t *head = L"";
    if (wcsncmp(w, L"\\\\?\\UNC\\", 8) == 0) {
        head = L"//";
        w += 8;
    } else if (wcsncmp(w, L"\\\\?\\", 4) == 0 && w[4] != L'\0' && w[5] == L':') {
        w += 4;
    }
    char *s = utf8_of(w);
    if (s == NULL) {
        return -ENOMEM;
    }
    size_t h = wcslen(head), k = strlen(s);
    bool fits = h + k <= n;
    if (fits) {
        memset(to, '/', h);
        for (size_t i = 0; i < k; i += 1) {
            to[h + i] = s[i] == '\\' ? '/' : (uint8_t)s[i];
        }
    }
    free(s);
    return fits ? (ptrdiff_t)(h + k) : -ENAMETOOLONG;
}

enum { PLAIN_FILE, PROGRAM, SCRIPT };

/* What the system does with a file of this name when it is started. */
static int ending_of(const wchar_t *s, size_t n) {
    /* It doesn't see these at the end. */
    while (n > 0 && (s[n - 1] == L'.' || s[n - 1] == L' ')) {
        n -= 1;
    }
    if (n < 4) {
        return PLAIN_FILE;
    }
    const wchar_t *end = s + n - 4;
    return _wcsnicmp(end, L".exe", 4) == 0 || _wcsnicmp(end, L".com", 4) == 0   ? PROGRAM
           : _wcsnicmp(end, L".bat", 4) == 0 || _wcsnicmp(end, L".cmd", 4) == 0 ? SCRIPT
                                                                                 : PLAIN_FILE;
}

/* -------------------------------------------------------------- files */

enum { HOW_READ = 1, HOW_WRITE = 2, HOW_ADD = 4, HOW_MAKE = 8, HOW_CUT = 16, HOW_NEW = 32 };

/* This program holds the lock of the file (`zx_os_lock`). Beside the flags of zex_win.h, so
 * that it is gone when the file is closed. */
#define HAS_LOCK 64

/* `openat`, which only the kernel's own interface has. */
typedef NTSTATUS(NTAPI *nt_create)(PHANDLE, ACCESS_MASK, POBJECT_ATTRIBUTES, PIO_STATUS_BLOCK,
                                   PLARGE_INTEGER, ULONG, ULONG, ULONG, ULONG, PVOID, ULONG);
typedef ULONG(NTAPI *nt_error)(NTSTATUS);

/* Opens `name` in the open directory `at`. No link is ever followed, neither `name` nor `at`,
 * even if somebody makes one of it meanwhile. On an error the last error is set. */
static HANDLE open_in(HANDLE at, wchar_t *name, size_t bytes, ACCESS_MASK want) {
    HMODULE nt = GetModuleHandleW(L"ntdll.dll");
    nt_create create = (nt_create)(void *)GetProcAddress(nt, "NtCreateFile");
    nt_error error = (nt_error)(void *)GetProcAddress(nt, "RtlNtStatusToDosError");
    if (create == NULL || error == NULL) {
        SetLastError(ERROR_CALL_NOT_IMPLEMENTED);
        return INVALID_HANDLE_VALUE;
    }
    UNICODE_STRING s = {(USHORT)bytes, (USHORT)bytes, name};
    /* Windows 10 before 1709 doesn't know the attribute. */
    ULONG attributes[2] = {OBJ_DONT_REPARSE, 0};
    DWORD e = ERROR_INVALID_PARAMETER;
    for (int i = 0; i < 2 && e == ERROR_INVALID_PARAMETER; i += 1) {
        OBJECT_ATTRIBUTES o = {.Length = sizeof o,
                               .RootDirectory = at,
                               .ObjectName = &s,
                               .Attributes = attributes[i]};
        IO_STATUS_BLOCK io;
        HANDLE h;
        NTSTATUS r = create(&h, want | SYNCHRONIZE, &o, &io, NULL, 0, SHARE_ALL, FILE_OPEN,
                            FILE_OPEN_REPARSE_POINT | FILE_OPEN_FOR_BACKUP_INTENT |
                                FILE_SYNCHRONOUS_IO_NONALERT,
                            NULL, 0);
        if (r >= 0) {
            return h;
        }
        e = error(r);
    }
    SetLastError(e);
    return INVALID_HANDLE_VALUE;
}

/* The same file or directory opened again with other rights, whatever its name is by now.
 * `ReOpenFile` refuses directories. */
static HANDLE reopen(HANDLE h, DWORD want) { return open_in(h, L"", 0, want); }

static int set_mode(HANDLE h, uint32_t mode) {
    FILE_BASIC_INFO b;
    if (!GetFileInformationByHandleEx(h, FileBasicInfo, &b, sizeof b)) {
        return last_error();
    }
    bool writes = (mode & 0200) != 0;
    if ((b.FileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0) {
        /* The attribute does not keep anybody from writing to a directory. */
        return writes ? 0 : ENOTSUP;
    }
    if (writes == ((b.FileAttributes & FILE_ATTRIBUTE_READONLY) == 0)) {
        return 0;
    }
    DWORD a = b.FileAttributes ^ FILE_ATTRIBUTE_READONLY;
    /* Zeros leave the times as they are; no attributes at all would mean that too. */
    b = (FILE_BASIC_INFO){.FileAttributes = a != 0 ? a : FILE_ATTRIBUTE_NORMAL};
    if (SetFileInformationByHandle(h, FileBasicInfo, &b, sizeof b)) {
        return 0;
    }
    /* The file is open only for reading, which is enough elsewhere. */
    HANDLE again = GetLastError() == ERROR_ACCESS_DENIED ? reopen(h, FILE_WRITE_ATTRIBUTES)
                                                         : INVALID_HANDLE_VALUE;
    bool done = again != INVALID_HANDLE_VALUE &&
                SetFileInformationByHandle(again, FileBasicInfo, &b, sizeof b);
    int e = done ? 0 : last_error();
    close_handle(again);
    return e;
}

/* The owner's right to write is the one that Windows has: the read-only attribute. */
int32_t zx_os_set_mode(int32_t file, uint32_t mode) {
    zx_w_file f;
    return zx_w_get(file, &f) ? -set_mode(f.h, mode) : -zx_errno();
}

static void open_now(void *arg) {
    call *c = arg;
    int how = c->how;
    int writes = how & (HOW_WRITE | HOW_ADD);
    int f = how & HOW_READ ? (writes ? O_RDWR : O_RDONLY) : O_WRONLY;
    f |= how & HOW_ADD ? O_APPEND : 0;
    f |= how & HOW_MAKE ? O_CREAT : 0;
    f |= how & HOW_CUT ? O_TRUNC : 0;
    f |= how & HOW_NEW ? O_CREAT | O_EXCL : 0;
    int r;
    if ((f & O_CREAT) != 0 && (c->mode & 0200) == 0) {
        /* Only a new file becomes read-only, so find out whether it is one. */
        r = zx_w_open(c->path, f | O_EXCL, (int)c->mode);
        if (r >= 0) {
            c->r = r;
            return;
        }
        if ((f & O_EXCL) != 0 || zx_errno() != EEXIST) {
            c->r = -zx_errno();
            return;
        }
    }
    r = zx_w_open(c->path, f, (int)c->mode);
    c->r = r < 0 ? -zx_errno() : r;
}

int32_t zx_os_open(int8_t *path, int32_t how, uint32_t mode) {
    AWAY(open, .path = (const char *)path, .how = how, .mode = mode);
    return (int32_t)c.r;
}

/* Who may do what with the file at `path`, for the caller to free. NULL if its disk keeps nothing
 * of the kind, or with an error in `*e`. */
static SECURITY_DESCRIPTOR *rules_of(const char *path, int *e) {
    *e = ENOMEM;
    wchar_t *w = zx_w_path(path);
    if (w == NULL) {
        *e = zx_errno();
        return NULL;
    }
    HANDLE h = CreateFileW(w, READ_CONTROL | FILE_READ_ATTRIBUTES, SHARE_ALL, NULL, OPEN_EXISTING,
                           FILE_FLAG_BACKUP_SEMANTICS | ZX_W_NOT_AS_US, NULL);
    *e = h == INVALID_HANDLE_VALUE ? last_error() : 0;
    free(w);
    DWORD disk, n = 0;
    SECURITY_DESCRIPTOR *d = NULL;
    if (*e == 0 && !GetVolumeInformationByHandleW(h, NULL, 0, NULL, NULL, &disk, NULL, 0)) {
        *e = last_error();
    }
    if (*e == 0 && (disk & FILE_PERSISTENT_ACLS) != 0) {
        /* The first call only asks for the size. */
        GetKernelObjectSecurity(h, DACL_SECURITY_INFORMATION, NULL, 0, &n);
        d = malloc(n);
        if (d == NULL) {
            *e = ENOMEM;
        } else if (!GetKernelObjectSecurity(h, DACL_SECURITY_INFORMATION, d, n, &n)) {
            *e = last_error();
            free(d);
            d = NULL;
        }
    }
    close_handle(h);
    return d;
}

/* Opens a new file that the same people may use as the one at `other`, from the start. */
static void open_like_now(void *arg) {
    call *c = arg;
    int e;
    SECURITY_DESCRIPTOR *d = rules_of(c->other, &e);
    if (d == NULL) {
        if (e != 0) {
            c->r = -e;
        } else {
            open_now(arg);
        }
        return;
    }
    /* A new file gets the rules of its directory on top, unless these say that they are all. */
    SECURITY_DESCRIPTOR_CONTROL was = d->Control;
    d->Control |= SE_DACL_PROTECTED;
    SECURITY_ATTRIBUTES own = {sizeof own, d, FALSE};
    int fd = zx_w_open_own(c->path, O_WRONLY | O_CREAT | O_EXCL, (int)c->mode, &own);
    c->r = fd < 0 ? -zx_errno() : fd;
    zx_w_file f;
    if (fd >= 0 && zx_w_get(fd, &f)) {
        /* Now that nobody else has it open: whether they follow the directory, as before. */
        d->Control = was | ((was & SE_DACL_AUTO_INHERITED) != 0 ? SE_DACL_AUTO_INHERIT_REQ : 0);
        HANDLE again = reopen(f.h, WRITE_DAC);
        DWORD what = DACL_SECURITY_INFORMATION |
                     ((was & SE_DACL_PROTECTED) != 0 ? PROTECTED_DACL_SECURITY_INFORMATION
                                                     : UNPROTECTED_DACL_SECURITY_INFORMATION);
        if (again == INVALID_HANDLE_VALUE || !SetKernelObjectSecurity(again, what, d)) {
            c->r = -last_error();
            zx_w_close(fd);
        }
        close_handle(again);
    }
    free(d);
}

int32_t zx_os_open_like(int8_t *path, uint32_t mode, int8_t *other) {
    AWAY(open_like, .path = (const char *)path, .mode = mode, .other = (const char *)other);
    return (int32_t)c.r;
}

int64_t zx_os_seek(int32_t file, int64_t to, bool from_here) {
    zx_w_file f;
    if (!zx_w_get(file, &f)) {
        return -zx_errno();
    }
    if (f.kind != ZX_W_FILE) {
        /* The system says yes for some of these. */
        return f.kind == ZX_W_DIR ? -EINVAL : -ESPIPE;
    }
    LARGE_INTEGER by = {.QuadPart = to}, r;
    return SetFilePointerEx(f.h, by, &r, from_here ? FILE_CURRENT : FILE_BEGIN) ? r.QuadPart
                                                                                : -last_error();
}

static void sync_now(void *arg) {
    call *c = arg;
    zx_w_file f;
    if (!zx_w_get(c->file, &f)) {
        c->r = -zx_errno();
        return;
    }
    if (f.kind != ZX_W_FILE && f.kind != ZX_W_DIR) {
        /* For a pipe the system would wait until the other end has read everything. */
        c->r = -EINVAL;
        return;
    }
    if (FlushFileBuffers(f.h)) {
        return;
    }
    /* That needs the right to write, which elsewhere it doesn't. */
    HANDLE again = GetLastError() == ERROR_ACCESS_DENIED ? reopen(f.h, GENERIC_WRITE)
                                                         : INVALID_HANDLE_VALUE;
    c->r = again != INVALID_HANDLE_VALUE && FlushFileBuffers(again) ? 0 : -last_error();
    close_handle(again);
}

int32_t zx_os_sync(int32_t file) {
    AWAY(sync, .file = file);
    return (int32_t)c.r;
}

/* The pauses when asking again and again, since the system notifies nobody. */
#define FIRST_PAUSE 50000
#define LONGEST_PAUSE 20000000

static int64_t longer(int64_t ns) {
    return ns < LONGEST_PAUSE / 2 ? ns * 2 : LONGEST_PAUSE;
}

/* A lock here keeps everybody from reading and writing what is locked, not only those who
 * lock too. So it is one byte where no file has any. */
static OVERLAPPED lock_place(void) {
    return (OVERLAPPED){.Offset = 0xFFFFFFFE, .OffsetHigh = 0x7FFFFFFF};
}

/* A file that is open only for adding to it can't be locked: it is opened once more, and that
 * holds the lock until it is given back. */
typedef struct twin {
    struct twin *next;
    int32_t file;
    HANDLE h;
} twin;
static twin *twins;
static SRWLOCK twins_lock = SRWLOCK_INIT;

/* `stale`: only one that an earlier file of this number left, closed with its lock. */
static HANDLE take_twin(int32_t file, bool stale) {
    HANDLE h = NULL;
    AcquireSRWLockExclusive(&twins_lock);
    zx_w_file f;
    if (stale && zx_w_get(file, &f) && (f.flags & HAS_LOCK) != 0) {
        ReleaseSRWLockExclusive(&twins_lock);
        return NULL;
    }
    for (twin **p = &twins; *p != NULL; p = &(*p)->next) {
        twin *t = *p;
        if (t->file == file) {
            h = t->h;
            *p = t->next;
            free(t);
            break;
        }
    }
    ReleaseSRWLockExclusive(&twins_lock);
    return h;
}

/* Together with the flag, so that nobody takes it for a stale one. */
static bool keep_twin(int32_t file, HANDLE h, int flags) {
    twin *t = malloc(sizeof *t);
    if (t == NULL) {
        return false;
    }
    AcquireSRWLockExclusive(&twins_lock);
    *t = (twin){twins, file, h};
    twins = t;
    zx_w_set_flags(file, flags | HAS_LOCK);
    ReleaseSRWLockExclusive(&twins_lock);
    return true;
}

/* One attempt; -EAGAIN: another open file has the lock, and `waits` is false. */
static int32_t lock_once(int32_t file, bool waits) {
    zx_w_file f;
    if (!zx_w_get(file, &f)) {
        return -zx_errno();
    }
    /* Locking twice through one open file is no error elsewhere. Here it would wait for itself.
     * Another thread may have done it just now. */
    if ((f.flags & HAS_LOCK) != 0) {
        return 0;
    }
    HANDLE h = f.h;
    bool adds = (f.flags & ZX_W_APPEND) != 0;
    if (adds) {
        close_handle(take_twin(file, true));
        h = reopen(f.h, FILE_WRITE_DATA);
        if (h == INVALID_HANDLE_VALUE) {
            return -last_error();
        }
    }
    OVERLAPPED at = lock_place();
    DWORD how = LOCKFILE_EXCLUSIVE_LOCK | (waits ? 0 : LOCKFILE_FAIL_IMMEDIATELY);
    int32_t r = 0;
    if (!LockFileEx(h, how, 0, 1, 0, &at)) {
        r = GetLastError() == ERROR_LOCK_VIOLATION ? -EAGAIN : -last_error();
    } else if (!adds) {
        zx_w_set_flags(file, f.flags | HAS_LOCK);
    } else if (!keep_twin(file, h, f.flags)) {
        r = -ENOMEM;
    }
    if (adds && r != 0) {
        CloseHandle(h);
    }
    return r;
}

/* A task must not wait on a thread for a lock that another task holds: that one
 * may need the thread to continue. */
int32_t zx_os_lock(int32_t file, bool on) {
    zx_w_file f;
    if (!zx_w_get(file, &f)) {
        return -zx_errno();
    }
    if (f.kind != ZX_W_FILE) {
        return -EINVAL;
    }
    if (((f.flags & HAS_LOCK) != 0) == on) {
        return 0;
    }
    if (on) {
        for (int64_t ns = FIRST_PAUSE;; ns = longer(ns)) {
            int32_t r = lock_once(file, false);
            if (r != -EAGAIN) {
                return r;
            }
            /* The task may leave from here, so nothing is open. */
            if (!zx_pause(ns)) {
                return lock_once(file, true);
            }
        }
    }
    HANDLE h = (f.flags & ZX_W_APPEND) != 0 ? take_twin(file, false) : NULL;
    OVERLAPPED at = lock_place();
    bool done = UnlockFileEx(h != NULL ? h : f.h, 0, 1, 0, &at);
    int32_t r = done ? 0 : -last_error();
    close_handle(h);
    zx_w_set_flags(file, f.flags & ~HAS_LOCK);
    return r;
}

/* ------------------------------------------------- what is there */

/* A symbolic link, a junction, or another file that stands for a different one. */
static bool is_link(DWORD attributes, DWORD tag) {
    return (attributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0 && IsReparseTagNameSurrogate(tag);
}

static int64_t kind_of(DWORD attributes, DWORD tag) {
    return is_link(attributes, tag)                          ? 2
           : (attributes & FILE_ATTRIBUTE_DIRECTORY) != 0 ? 1
           : (attributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0 && tag == IO_REPARSE_TAG_AF_UNIX
               ? 3
               : 0;
}

/* Whether the system would start the file: that is up to its name. */
static bool can_run(HANDLE h) {
    union {
        FILE_NAME_INFO i;
        wchar_t room[300];
    } few;
    FILE_NAME_INFO *i = &few.i;
    bool there = GetFileInformationByHandleEx(h, FileNameInfo, i, sizeof few);
    if (!there && GetLastError() == ERROR_MORE_DATA) {
        DWORD size = (DWORD)sizeof *i + i->FileNameLength;
        i = malloc(size);
        there = i != NULL && GetFileInformationByHandleEx(h, FileNameInfo, i, size);
    }
    bool r = there && ending_of(i->FileName, i->FileNameLength / sizeof(wchar_t)) != PLAIN_FILE;
    if (i != &few.i) {
        free(i);
    }
    return r;
}

/* The attribute says nothing about writing to a directory, only about its icon. */
static int64_t mode_of(int64_t kind, DWORD attributes, bool runs) {
    if (kind == 2) {
        return 0777;
    }
    if (kind == 1) {
        return 0755;
    }
    int64_t m = (attributes & FILE_ATTRIBUTE_READONLY) != 0 ? 0444 : 0644;
    return runs ? m | 0111 : m;
}

/* From 100 ns since 1601 to ms since 1970, downwards. */
static int64_t ms_of(FILETIME t) {
    int64_t n = (int64_t)((uint64_t)t.dwHighDateTime << 32 | t.dwLowDateTime);
    n -= 116444736000000000;
    return n >= 0 ? n / 10000 : -((-n + 9999) / 10000);
}

static int put_info(HANDLE h, int64_t *to) {
    if (GetFileType(h) != FILE_TYPE_DISK) {
        /* A pipe, a socket, a console, `NUL`. */
        memset(to, 0, 6 * sizeof *to);
        to[0] = 3;
        to[3] = 0666;
        return 0;
    }
    BY_HANDLE_FILE_INFORMATION i;
    if (!GetFileInformationByHandle(h, &i)) {
        return last_error();
    }
    FILE_ATTRIBUTE_TAG_INFO t = {0};
    if ((i.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0) {
        GetFileInformationByHandleEx(h, FileAttributeTagInfo, &t, sizeof t);
    }
    to[0] = kind_of(i.dwFileAttributes, t.ReparseTag);
    to[1] = (int64_t)((uint64_t)i.nFileSizeHigh << 32 | i.nFileSizeLow);
    to[2] = ms_of(i.ftLastWriteTime);
    to[3] = mode_of(to[0], i.dwFileAttributes, to[0] == 0 && can_run(h));
    to[4] = (int64_t)i.dwVolumeSerialNumber;
    to[5] = (int64_t)((uint64_t)i.nFileIndexHigh << 32 | i.nFileIndexLow);
    /* That number isn't unique everywhere; this one is, and on NTFS its upper half is 0. */
    FILE_ID_INFO id;
    if (GetFileInformationByHandleEx(h, FileIdInfo, &id, sizeof id)) {
        uint64_t half[2];
        memcpy(half, &id.FileId, sizeof half);
        to[4] = (int64_t)id.VolumeSerialNumber;
        to[5] = (int64_t)(half[0] ^ half[1] * 0x9E3779B97F4A7C15ULL);
    }
    return 0;
}

static wchar_t *whole_path(const wchar_t *w);

/* What the directory says about a file that nobody may open, not even to ask, such as the
 * one the system swaps to. */
static bool info_from_dir(const wchar_t *w, bool of_link, int64_t *to) {
    WIN32_FIND_DATAW d;
    HANDLE h = FindFirstFileW(w, &d);
    if (h == INVALID_HANDLE_VALUE) {
        return false;
    }
    FindClose(h);
    int64_t kind = kind_of(d.dwFileAttributes, d.dwReserved0);
    if (kind == 2 && !of_link) {
        return false;
    }
    bool runs = kind == 0 && ending_of(d.cFileName, wcslen(d.cFileName)) != PLAIN_FILE;
    memset(to, 0, 6 * sizeof *to);
    to[0] = kind;
    to[1] = (int64_t)((uint64_t)d.nFileSizeHigh << 32 | d.nFileSizeLow);
    to[2] = ms_of(d.ftLastWriteTime);
    to[3] = mode_of(kind, d.dwFileAttributes, runs);
    /* It doesn't tell which file it is. Two must not look like one, so its name has to do. */
    wchar_t *whole = whole_path(w);
    uint64_t name = 0xCBF29CE484222325;
    for (const wchar_t *s = whole != NULL ? whole : w; *s != L'\0'; s += 1) {
        name = (name ^ (uint64_t)towlower(*s)) * 0x100000001B3;
    }
    free(whole);
    to[4] = -1;
    to[5] = (int64_t)name;
    return true;
}

static HANDLE open_to_ask(const wchar_t *w, bool of_link) {
    return CreateFileW(w, FILE_READ_ATTRIBUTES, SHARE_ALL, NULL, OPEN_EXISTING,
                       (of_link ? THE_LINK : FILE_FLAG_BACKUP_SEMANTICS) | ZX_W_NOT_AS_US, NULL);
}

/* Kind, size, time of the last change in ms, mode, and which file it is. */
static void info_now(void *arg) {
    call *c = arg;
    wchar_t *w = zx_w_path(c->path);
    if (w == NULL) {
        c->r = -zx_errno();
        return;
    }
    HANDLE h = open_to_ask(w, c->of_link);
    if (h == INVALID_HANDLE_VALUE && !c->of_link && GetLastError() == ERROR_CANT_ACCESS_FILE) {
        /* The programs from the store: no link, but nobody can open them either. */
        h = open_to_ask(w, true);
    }
    if (h != INVALID_HANDLE_VALUE) {
        c->r = -put_info(h, c->to);
        CloseHandle(h);
    } else {
        c->r = -last_error();
        if ((c->r == -EACCES || c->r == -EBUSY) && info_from_dir(w, c->of_link, c->to)) {
            c->r = 0;
        }
    }
    free(w);
}

int32_t zx_os_info(int8_t *path, bool of_link, int64_t *to) {
    AWAY(info, .path = (const char *)path, .of_link = of_link, .to = to);
    return (int32_t)c.r;
}

int32_t zx_os_file_info(int32_t file, int64_t *to) {
    zx_w_file f;
    return zx_w_get(file, &f) ? -put_info(f.h, to) : -zx_errno();
}

static void real_now(void *arg) {
    call *c = arg;
    wchar_t *w = zx_w_path(c->path);
    if (w == NULL) {
        c->r = -zx_errno();
        return;
    }
    HANDLE h = open_to_ask(w, false);
    free(w);
    if (h == INVALID_HANDLE_VALUE) {
        c->r = -last_error();
        return;
    }
    DWORD room = GetFinalPathNameByHandleW(h, NULL, 0, FILE_NAME_NORMALIZED | VOLUME_NAME_DOS);
    wchar_t *whole = room != 0 ? malloc(((size_t)room + 1) * sizeof *whole) : NULL;
    if (room == 0) {
        c->r = -last_error();
    } else if (whole == NULL) {
        c->r = -ENOMEM;
    } else {
        DWORD k = GetFinalPathNameByHandleW(h, whole, room + 1,
                                            FILE_NAME_NORMALIZED | VOLUME_NAME_DOS);
        /* Too long now: somebody renamed it in between. */
        c->r = k == 0 ? -last_error() : k > room ? -ENOENT : give_path(whole, c->at, c->n);
    }
    free(whole);
    CloseHandle(h);
}

int32_t zx_os_real(int8_t *path, uint8_t *to, size_t n) {
    AWAY(real, .path = (const char *)path, .at = to, .n = n);
    return (int32_t)c.r;
}

/* ------------------------------------------- making, removing, renaming */

static void make_dir_now(void *arg) {
    call *c = arg;
    wchar_t *w = zx_w_path(c->path);
    if (w == NULL) {
        c->r = -zx_errno();
        return;
    }
    if (!CreateDirectoryW(w, NULL)) {
        int e = last_error();
        /* For `C:/` the system says that access is denied. */
        bool there = (e == EACCES || e == EBUSY) && GetFileAttributesW(w) != INVALID_FILE_ATTRIBUTES;
        c->r = there ? -EEXIST : -e;
    }
    free(w);
}

int32_t zx_os_make_dir(int8_t *path) {
    AWAY(make_dir, .path = (const char *)path);
    return (int32_t)c.r;
}

/* Whether the disk, or this version of the system, doesn't know what was asked for: the disk
 * isn't NTFS, or Windows 10 is older than 1809. */
static bool is_unknown(DWORD e) {
    return e == ERROR_INVALID_PARAMETER || e == ERROR_NOT_SUPPORTED ||
           e == ERROR_INVALID_FUNCTION || e == ERROR_CALL_NOT_IMPLEMENTED;
}

/* Removes the file, the link or the empty directory `h`: its name is gone once `h` is closed,
 * even if others have it open. Returns an `errno`. */
static int remove_open(HANDLE h) {
    FILE_DISPOSITION_INFO_EX x = {FILE_DISPOSITION_FLAG_DELETE |
                                  FILE_DISPOSITION_FLAG_POSIX_SEMANTICS |
                                  FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE};
    if (SetFileInformationByHandle(h, FileDispositionInfoEx, &x, sizeof x)) {
        return 0;
    }
    if (!is_unknown(GetLastError())) {
        return last_error();
    }
    /* The old way: the name stays until everybody has closed the file, and nothing that is
     * read-only is removed. */
    FILE_DISPOSITION_INFO d = {TRUE};
    if (SetFileInformationByHandle(h, FileDispositionInfo, &d, sizeof d)) {
        return 0;
    }
    int e = last_error();
    FILE_BASIC_INFO b;
    if (e != EACCES || !GetFileInformationByHandleEx(h, FileBasicInfo, &b, sizeof b) ||
        (b.FileAttributes & FILE_ATTRIBUTE_READONLY) == 0) {
        return e;
    }
    HANDLE again = reopen(h, FILE_WRITE_ATTRIBUTES);
    FILE_BASIC_INFO with = {.FileAttributes = b.FileAttributes};
    FILE_BASIC_INFO without = {.FileAttributes = (b.FileAttributes & ~FILE_ATTRIBUTE_READONLY) |
                                                 FILE_ATTRIBUTE_NORMAL};
    if (again != INVALID_HANDLE_VALUE &&
        SetFileInformationByHandle(again, FileBasicInfo, &without, sizeof without)) {
        e = SetFileInformationByHandle(h, FileDispositionInfo, &d, sizeof d) ? 0 : last_error();
        if (e != 0) {
            SetFileInformationByHandle(again, FileBasicInfo, &with, sizeof with);
        }
    }
    close_handle(again);
    return e;
}

/* What is at `path`, itself and not what it points to, to be removed or renamed. */
static HANDLE open_to_move(const char *path, int *e) {
    wchar_t *w = zx_w_path(path);
    if (w == NULL) {
        *e = zx_errno();
        return INVALID_HANDLE_VALUE;
    }
    HANDLE h = CreateFileW(w, DELETE | FILE_READ_ATTRIBUTES, SHARE_ALL, NULL, OPEN_EXISTING,
                           THE_LINK | ZX_W_NOT_AS_US, NULL);
    *e = h == INVALID_HANDLE_VALUE ? last_error() : 0;
    free(w);
    return h;
}

/* A new file for reading and writing in a directory where others may write too: from the start
 * only we come in. Its name goes through the handle, so no other file can get in its way. */
static void open_ours_now(void *arg) {
    call *c = arg;
    SECURITY_ATTRIBUTES own = {sizeof own, zx_w_only_us(), FALSE};
    if (own.lpSecurityDescriptor == NULL) {
        c->r = -last_error();
        return;
    }
    int fd = zx_w_open_own(c->path, O_RDWR | O_CREAT | O_EXCL, 0600, &own);
    c->r = fd < 0 ? -zx_errno() : fd;
    LocalFree(own.lpSecurityDescriptor);
    zx_w_file f;
    if (fd < 0 || !zx_w_get(fd, &f)) {
        return;
    }
    HANDLE again = reopen(f.h, DELETE | FILE_READ_ATTRIBUTES);
    int e = again == INVALID_HANDLE_VALUE ? last_error() : remove_open(again);
    close_handle(again);
    if (e != 0) {
        zx_w_close(fd);
        c->r = -e;
    }
}

int32_t zx_os_open_ours(int8_t *path) {
    AWAY(open_ours, .path = (const char *)path);
    return (int32_t)c.r;
}

static void remove_now(void *arg) {
    call *c = arg;
    int e;
    HANDLE h = open_to_move(c->path, &e);
    if (h != INVALID_HANDLE_VALUE) {
        e = remove_open(h);
        CloseHandle(h);
    }
    c->r = -e;
}

int32_t zx_os_remove(int8_t *path) {
    AWAY(remove, .path = (const char *)path);
    return (int32_t)c.r;
}

static bool is_dots(const wchar_t *s, size_t n) {
    return (n == 1 && s[0] == L'.') || (n == 2 && s[0] == L'.' && s[1] == L'.');
}

/* An entry takes at most 580 bytes. */
#define ROWS 8192

/* So deep a directory can be; each takes two handles and some of the stack. */
#define DEEPEST 2000

static int remove_tree(HANDLE h, int depth);

/* Removes what is in the directory `d`, once through. `*some`: there was something. */
static int empty_once(HANDLE d, char *rows, int depth, bool *some) {
    FILE_INFO_BY_HANDLE_CLASS how = FileFullDirectoryRestartInfo;
    while (GetFileInformationByHandleEx(d, how, rows, ROWS)) {
        how = FileFullDirectoryInfo;
        for (char *at = rows;;) {
            FILE_FULL_DIR_INFO *x = (FILE_FULL_DIR_INFO *)(void *)at;
            if (!is_dots(x->FileName, x->FileNameLength / sizeof(wchar_t))) {
                *some = true;
                HANDLE h = open_in(d, x->FileName, x->FileNameLength,
                                   DELETE | FILE_READ_ATTRIBUTES);
                int e = h != INVALID_HANDLE_VALUE ? remove_tree(h, depth + 1) : last_error();
                /* If it is gone already, somebody else is removing too. */
                if (e != 0 && e != ENOENT) {
                    return e;
                }
            }
            if (x->NextEntryOffset == 0) {
                break;
            }
            at += x->NextEntryOffset;
        }
    }
    DWORD e = GetLastError();
    return e == ERROR_NO_MORE_FILES || e == ERROR_FILE_NOT_FOUND ? 0 : last_error();
}

/* Removes `h` with everything in it, and closes it. A link is removed, never followed: only a
 * real directory can have something in it. */
static int remove_tree(HANDLE h, int depth) {
    int e = remove_open(h);
    if (e != ENOTEMPTY || depth == DEEPEST) {
        CloseHandle(h);
        return e == ENOTEMPTY ? ENAMETOOLONG : e;
    }
    char *rows = malloc(ROWS);
    HANDLE d = rows != NULL ? reopen(h, FILE_LIST_DIRECTORY) : INVALID_HANDLE_VALUE;
    if (d == INVALID_HANDLE_VALUE) {
        e = rows != NULL ? last_error() : ENOMEM;
        free(rows);
        CloseHandle(h);
        return e;
    }
    /* What is removed while a directory is being read may hide other names, and somebody may
     * put new ones there. Without POSIX semantics a name can stay for a moment. */
    for (int tries = 0; e == ENOTEMPTY && tries < 9; tries += 1) {
        bool some = true;
        for (e = 0; e == 0 && some;) {
            some = false;
            e = empty_once(d, rows, depth, &some);
        }
        e = e == 0 ? remove_open(h) : e;
        if (e == ENOTEMPTY) {
            Sleep(1U << tries);
        }
    }
    free(rows);
    CloseHandle(d);
    CloseHandle(h);
    return e;
}

static void remove_all_now(void *arg) {
    call *c = arg;
    int e;
    HANDLE h = open_to_move(c->path, &e);
    if (h != INVALID_HANDLE_VALUE) {
        e = remove_tree(h, 0);
    }
    c->r = e == ENOENT ? 0 : -e;
}

int32_t zx_os_remove_all(int8_t *path) {
    AWAY(remove_all, .path = (const char *)path);
    return (int32_t)c.r;
}

#ifndef FILE_RENAME_FLAG_IGNORE_READONLY_ATTRIBUTE
#define FILE_RENAME_FLAG_IGNORE_READONLY_ATTRIBUTE 0x40
#endif

/* The old way: it doesn't replace what is read-only, or what others have open. */
static int rename_by_name(const wchar_t *from, const wchar_t *to) {
    if (MoveFileExW(from, to, MOVEFILE_REPLACE_EXISTING)) {
        return 0;
    }
    int e = last_error();
    DWORD a = GetFileAttributesW(to);
    if (e == EACCES && a != INVALID_FILE_ATTRIBUTES && (a & FILE_ATTRIBUTE_READONLY) != 0 &&
        (a & FILE_ATTRIBUTE_DIRECTORY) == 0 &&
        SetFileAttributesW(to, (a & ~(DWORD)FILE_ATTRIBUTE_READONLY) | FILE_ATTRIBUTE_NORMAL)) {
        e = MoveFileExW(from, to, MOVEFILE_REPLACE_EXISTING) ? 0 : last_error();
        if (e != 0) {
            SetFileAttributesW(to, a);
        }
    }
    return e;
}

/* `to` is replaced at once: whoever opens it gets the old file or the new one. */
static int rename_open(HANDLE h, const wchar_t *from, const wchar_t *to) {
    size_t n = wcslen(to) * sizeof *to;
    size_t size = sizeof(FILE_RENAME_INFO) + n;
    FILE_RENAME_INFO *i = calloc(1, size);
    if (i == NULL) {
        return ENOMEM;
    }
    i->Flags = FILE_RENAME_FLAG_REPLACE_IF_EXISTS | FILE_RENAME_FLAG_POSIX_SEMANTICS |
               FILE_RENAME_FLAG_IGNORE_READONLY_ATTRIBUTE;
    i->FileNameLength = (DWORD)n;
    memcpy(i->FileName, to, n);
    bool done = SetFileInformationByHandle(h, FileRenameInfoEx, i, (DWORD)size);
    DWORD why = done ? 0 : GetLastError();
    free(i);
    if (done) {
        return 0;
    }
    if (is_unknown(why)) {
        int e = rename_by_name(from, to);
        /* That was no unknown request, but a directory that would go into itself. */
        return e == EACCES && why == ERROR_INVALID_PARAMETER ? EINVAL : e;
    }
    DWORD a = why == ERROR_ACCESS_DENIED ? GetFileAttributesW(to) : INVALID_FILE_ATTRIBUTES;
    if (a != INVALID_FILE_ATTRIBUTES && (a & FILE_ATTRIBUTE_DIRECTORY) != 0) {
        FILE_STANDARD_INFO s;
        if (GetFileInformationByHandleEx(h, FileStandardInfo, &s, sizeof s) && !s.Directory) {
            return EISDIR;
        }
    }
    int e = zx_w_errno(why);
    return e != 0 ? e : EIO;
}

static void rename_now(void *arg) {
    call *c = arg;
    int e = 0;
    wchar_t *from = zx_w_path(c->path);
    wchar_t *to = from != NULL ? zx_w_path(c->other) : NULL;
    if (to == NULL) {
        e = zx_errno();
    } else {
        HANDLE h = open_to_move(c->path, &e);
        if (h != INVALID_HANDLE_VALUE) {
            e = rename_open(h, from, to);
            CloseHandle(h);
        }
    }
    free(from);
    free(to);
    c->r = -e;
}

int32_t zx_os_rename(int8_t *from, int8_t *to) {
    AWAY(rename, .path = (const char *)from, .other = (const char *)to);
    return (int32_t)c.r;
}

/* ------------------------------------------------- reading a directory */

/* A directory being read, and the entries read ahead. */
typedef struct dir {
    HANDLE h;
    /* `end`: there are no more; `e`: the error that came then. */
    int e;
    bool end;
    /* The next entry in `rows`; NULL: they have all been returned. */
    char *at;
    /* The name returned last. */
    char name[256 * 3 + 1];
    _Alignas(8) char rows[ROWS];
} dir;

static void dir_open_now(void *arg) {
    call *c = arg;
    dir *d = c->p;
    d->h = INVALID_HANDLE_VALUE;
    wchar_t *w = zx_w_path(c->path);
    if (w == NULL) {
        d->e = zx_errno();
        return;
    }
    HANDLE h = CreateFileW(w, FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES, SHARE_ALL, NULL,
                           OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS | ZX_W_NOT_AS_US, NULL);
    free(w);
    FILE_STANDARD_INFO s = {.Directory = FALSE};
    if (h == INVALID_HANDLE_VALUE) {
        d->e = last_error();
    } else if (!GetFileInformationByHandleEx(h, FileStandardInfo, &s, sizeof s) || !s.Directory) {
        CloseHandle(h);
        d->e = ENOTDIR;
    } else {
        d->h = h;
    }
}

/* The directory, or null with the error in `e`. */
void *zx_os_dir_open(int8_t *path, int32_t *e) {
    dir *d = malloc(sizeof *d);
    if (d == NULL) {
        *e = -ENOMEM;
        return NULL;
    }
    d->e = 0;
    d->end = false;
    d->at = NULL;
    AWAY(dir_open, .path = (const char *)path, .p = d);
    *e = -d->e;
    if (d->e != 0) {
        free(d);
        return NULL;
    }
    return d;
}

static void dir_next_now(void *arg) {
    dir *d = ((call *)arg)->p;
    if (GetFileInformationByHandleEx(d->h, FileFullDirectoryInfo, d->rows, sizeof d->rows)) {
        d->at = d->rows;
        return;
    }
    DWORD e = GetLastError();
    d->end = true;
    /* The root of an empty disk has not even `.`. */
    d->e = e == ERROR_NO_MORE_FILES || e == ERROR_FILE_NOT_FOUND ? 0 : last_error();
}

/* The next name, valid until the next call; null at the end. */
uint8_t *zx_os_dir_next(void *p, int32_t *e, int32_t *kind) {
    dir *d = p;
    *e = 0;
    for (;;) {
        if (d->at == NULL && !d->end) {
            AWAY(dir_next, .p = d);
        }
        if (d->at == NULL) {
            *e = -d->e;
            return NULL;
        }
        const FILE_FULL_DIR_INFO *x = (const FILE_FULL_DIR_INFO *)(void *)d->at;
        d->at = x->NextEntryOffset != 0 ? d->at + x->NextEntryOffset : NULL;
        size_t n = x->FileNameLength / sizeof(wchar_t);
        if (is_dots(x->FileName, n)) {
            continue;
        }
        if (n > 256) {
            /* No disk has such names. */
            *e = -ENAMETOOLONG;
            return NULL;
        }
        zx_w_utf8(x->FileName, n, d->name);
        /* For whatever stands for another file, this field says what it is. */
        *kind = (int32_t)kind_of(x->FileAttributes, x->EaSize);
        return (uint8_t *)d->name;
    }
}

void zx_os_dir_close(void *p) {
    CloseHandle(((dir *)p)->h);
    free(p);
}

/* -------------------------------------------------------------- pipes */

/* How our end of a pipe is in the table: a call that would wait fails with EAGAIN. */
#define OUR_END (ZX_W_NONBLOCK | ZX_W_OVERLAPPED)

#define PIPE_ROOM 65536

/* For this user alone. */
typedef struct guard {
    SECURITY_ATTRIBUTES a;
    SECURITY_DESCRIPTOR d;
    _Alignas(8) char user[sizeof(TOKEN_USER) + SECURITY_MAX_SID_SIZE];
    _Alignas(8) char list[sizeof(ACL) + sizeof(ACCESS_ALLOWED_ACE) + SECURITY_MAX_SID_SIZE];
} guard;

static bool put_guard(guard *g) {
    HANDLE t;
    if (!OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &t)) {
        return false;
    }
    DWORD n;
    ACL *list = (ACL *)(void *)g->list;
    bool ok = GetTokenInformation(t, TokenUser, g->user, sizeof g->user, &n) &&
              InitializeAcl(list, sizeof g->list, ACL_REVISION) &&
              AddAccessAllowedAce(list, ACL_REVISION, GENERIC_ALL,
                                  ((TOKEN_USER *)(void *)g->user)->User.Sid) &&
              InitializeSecurityDescriptor(&g->d, SECURITY_DESCRIPTOR_REVISION) &&
              SetSecurityDescriptorDacl(&g->d, TRUE, list, FALSE);
    DWORD e = GetLastError();
    CloseHandle(t);
    SetLastError(e);
    g->a = (SECURITY_ATTRIBUTES){sizeof g->a, &g->d, FALSE};
    return ok;
}

/* A pipe, through a name that nobody can guess: only one with a name can have an end like ours,
 * for which the poller can wait. Theirs is an ordinary one, as programs expect it. No other
 * program inherits either of them. Returns an `errno`. */
static int pipe_of(bool we_read, HANDLE *ours, HANDLE *theirs) {
    uint64_t dice[2];
    guard g;
    if (zx_w_getentropy(dice, sizeof dice) != 0) {
        return zx_errno();
    }
    if (!put_guard(&g)) {
        return last_error();
    }
    wchar_t name[80];
    swprintf(name, sizeof name / sizeof *name, L"\\\\.\\pipe\\zex-%lx-%llx-%llx",
             (unsigned long)GetCurrentProcessId(), (unsigned long long)dice[0],
             (unsigned long long)dice[1]);
    HANDLE a = CreateNamedPipeW(name,
                                (we_read ? PIPE_ACCESS_INBOUND : PIPE_ACCESS_OUTBOUND) |
                                    FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
                                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_REJECT_REMOTE_CLIENTS,
                                1, PIPE_ROOM, PIPE_ROOM, 0, &g.a);
    if (a == INVALID_HANDLE_VALUE) {
        return last_error();
    }
    /* The second right is for asking about the pipe, as `CreatePipe` has it. */
    HANDLE b = CreateFileW(name,
                           we_read ? GENERIC_WRITE | FILE_READ_ATTRIBUTES
                                   : GENERIC_READ | FILE_WRITE_ATTRIBUTES,
                           0, NULL, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, NULL);
    /* A write that doesn't fit writes nothing instead of waiting (`write_pipe`). This is about
     * our end only: the other program sees an ordinary pipe. */
    DWORD at_once = PIPE_NOWAIT;
    if (b == INVALID_HANDLE_VALUE ||
        (!we_read && !SetNamedPipeHandleState(a, &at_once, NULL, NULL))) {
        int e = last_error();
        close_handle(b);
        CloseHandle(a);
        return e;
    }
    *ours = a;
    *theirs = b;
    return 0;
}

/* Our end by number. */
static int32_t number_of(HANDLE h) {
    int32_t f = zx_w_add(h, ZX_W_PIPE, OUR_END);
    if (f < 0) {
        return -zx_errno();
    }
    zx_forget(f);
    return f;
}

/* Writes what fits, or -EAGAIN. */
static ptrdiff_t write_pipe(HANDLE h, const uint8_t *from, size_t n) {
    HANDLE done = CreateEventW(NULL, TRUE, FALSE, NULL);
    if (done == NULL) {
        return -last_error();
    }
    /* The system writes all of it or nothing, so ask for less and less. A little is left to
     * wait for, as elsewhere: many tiny writes would only keep both sides busy. */
    const size_t least = n < 4096 ? n : 4096;
    ptrdiff_t r = -EAGAIN;
    for (size_t k = n < PIPE_ROOM ? n : PIPE_ROOM; r == -EAGAIN && k >= least; k /= 2) {
        OVERLAPPED o = {.hEvent = done};
        DWORD some = 0;
        if (!WriteFile(h, from, (DWORD)k, NULL, &o) && GetLastError() != ERROR_IO_PENDING) {
            r = -last_error();
        } else if (!GetOverlappedResult(h, &o, &some, TRUE)) {
            r = -last_error();
        } else if (some > 0) {
            r = (ptrdiff_t)some;
        }
    }
    CloseHandle(done);
    return r;
}

/* ------------------------------------------------------------ signals */

/* Who asked for which: the end of a pipe whose other end a task reads. Never removed. */
#define MOST_LISTENERS 64
static struct {
    int32_t which;
    HANDLE to;
} listeners[MOST_LISTENERS];
static int32_t listeners_n;

/* Runs in a thread that the system makes for it. */
static BOOL WINAPI on_event(DWORD what) {
    /* The numbers in `Signal` (std.proc): Ctrl+C and Ctrl+Break interrupt, a closed console has
     * hung up, and when the user leaves or the machine stops, programs are to end. */
    uint8_t i = what == CTRL_C_EVENT || what == CTRL_BREAK_EVENT ? 0
                : what == CTRL_CLOSE_EVENT                       ? 2
                                                                 : 1;
    bool told = false;
    int32_t n = __atomic_load_n(&listeners_n, __ATOMIC_ACQUIRE);
    for (int32_t k = 0; k < n; k += 1) {
        if ((listeners[k].which & 1 << i) != 0) {
            /* If it is full there is more than enough to read. */
            DWORD some;
            WriteFile(listeners[k].to, &i, 1, &some, NULL);
            told = true;
        }
    }
    if (told && i != 0) {
        /* Once this returns, the system ends the program. It does so anyway after a few seconds,
         * and until then the program can finish what it has to. */
        Sleep(INFINITE);
    }
    return told;
}

/* From now on the signals in `which` (one bit for each) come out of the pipe this returns,
 * each as its number, and do nothing else. */
int32_t zx_os_signals(int32_t which) {
    static SRWLOCK lock = SRWLOCK_INIT;
    static bool listens;
    HANDLE ours, theirs;
    int e = pipe_of(true, &ours, &theirs);
    if (e != 0) {
        return -e;
    }
    DWORD at_once = PIPE_NOWAIT;
    if (!SetNamedPipeHandleState(theirs, &at_once, NULL, NULL)) {
        e = last_error();
        CloseHandle(ours);
        CloseHandle(theirs);
        return -e;
    }
    int32_t file = number_of(ours);
    if (file < 0) {
        CloseHandle(theirs);
        return file;
    }
    AcquireSRWLockExclusive(&lock);
    int32_t n = listeners_n;
    e = n == MOST_LISTENERS ? EMFILE : 0;
    if (e == 0 && !listens) {
        listens = SetConsoleCtrlHandler(on_event, TRUE);
        e = listens ? 0 : last_error();
    }
    if (e == 0) {
        listeners[n].which = which;
        listeners[n].to = theirs;
        __atomic_store_n(&listeners_n, n + 1, __ATOMIC_RELEASE);
        if ((which & 1) != 0) {
            /* Whoever started us may have had Ctrl+C ignored. */
            SetConsoleCtrlHandler(NULL, FALSE);
        }
    }
    ReleaseSRWLockExclusive(&lock);
    if (e != 0) {
        zx_w_close(file);
        CloseHandle(theirs);
        return -e;
    }
    return file;
}

/* ------------------------------------------------ text for a new program */

/* UTF-16 that grows. */
typedef struct text {
    wchar_t *at;
    size_t n, room;
    bool no_memory;
} text;

static void add(text *t, const wchar_t *s, size_t n) {
    if (t->no_memory) {
        return;
    }
    if (t->room - t->n < n) {
        size_t room = (t->n + n) * 2;
        wchar_t *at = realloc(t->at, room * sizeof *at);
        if (at == NULL) {
            t->no_memory = true;
            return;
        }
        t->at = at;
        t->room = room;
    }
    memcpy(t->at + t->n, s, n * sizeof *s);
    t->n += n;
}

static void add_text(text *t, const wchar_t *s) { add(t, s, wcslen(s)); }

static void add_slashes(text *t, size_t n) {
    for (size_t i = 0; i < n; i += 1) {
        add(t, L"\\", 1);
    }
}

/* An argument for a program, which splits its command line itself, by the rules of Microsoft's
 * C library (`zx_w_args`): backslashes only count in front of a `"`. Those of MinGW, MSYS2 and
 * Cygwin also replace `*` by names of files, and `'` or `~` by something else, but not between
 * quotes. */
static void add_arg(text *t, const wchar_t *s) {
    bool quote = s[0] == L'\0' || wcspbrk(s, L" \t\n\v\"'*?[]{}~@") != NULL;
    size_t slashes = 0;
    add(t, L"\"", quote);
    for (; *s != L'\0'; s += 1) {
        if (*s == L'"') {
            add_slashes(t, slashes + 1);
        }
        slashes = *s == L'\\' ? slashes + 1 : 0;
        add(t, s, 1);
    }
    if (quote) {
        add_slashes(t, slashes);
        add(t, L"\"", 1);
    }
}

/* Whether `s` can stand in a command line of cmd.exe, between quotes.
 *
 * A .bat or .cmd file is run by cmd.exe, which reads its command line in its own way before
 * the script sees it (CVE-2024-24576): a `"` ends the quotes, whatever stands before it, and
 * then `&` or `|` start another command; `%` puts in a variable even between quotes; a new
 * line ends the command. There is no way to write these that every script understands, so an
 * argument with one of them is refused instead of guessed at. */
static bool is_safe(const wchar_t *s) {
    for (; *s != L'\0'; s += 1) {
        if (*s == L'"' || *s == L'%' || *s == L'\x7F' || (*s < L' ' && *s != L'\t')) {
            return false;
        }
    }
    return true;
}

/* An argument for a script, which has passed `is_safe`. */
static void add_script_arg(text *t, const wchar_t *s) {
    size_t n = wcslen(s);
    /* A script often writes "%~1", where a `\` at the end would hide the second quote. */
    bool quote = n == 0 || s[n - 1] == L'\\';
    for (size_t i = 0; i < n && !quote; i += 1) {
        wchar_t c = s[i];
        bool plain = (c >= L'0' && c <= L'9') || (c >= L'A' && c <= L'Z') ||
                     (c >= L'a' && c <= L'z') ||
                     (c < 0x80 && wcschr(L"#$*+-./:?@\\_", c) != NULL);
        quote = !plain;
    }
    add(t, L"\"", quote);
    add(t, s, n);
    if (quote) {
        size_t slashes = 0;
        while (slashes < n && s[n - 1 - slashes] == L'\\') {
            slashes += 1;
        }
        add_slashes(t, slashes);
        add(t, L"\"", 1);
    }
}

/* The length of the name of `name=value`; one that the system hides starts with a `=`. */
static size_t name_length(const wchar_t *s) {
    size_t n = 1;
    while (s[n] != L'\0' && s[n] != L'=') {
        n += 1;
    }
    return n;
}

static int compare_names(const wchar_t *a, const wchar_t *b) {
    return CompareStringOrdinal(a, (int)name_length(a), b, (int)name_length(b), TRUE) - CSTR_EQUAL;
}

typedef struct entry {
    wchar_t *s;
    size_t i;
} entry;

static int compare_entries(const void *a, const void *b) {
    const entry *x = a, *y = b;
    int r = compare_names(x->s, y->s);
    return r != 0 ? r : x->i < y->i ? -1 : 1;
}

/* The environment in the form of the system: sorted, each name once, whatever its case is.
 * Of two the later one counts, as the program's own come last. */
static int env_block(char **env, wchar_t **to) {
    size_t n = 0;
    while (env[n] != NULL) {
        n += 1;
    }
    entry *all = calloc(n + 1, sizeof *all);
    int e = all == NULL ? ENOMEM : 0;
    size_t k = 0;
    for (size_t i = 0; i < n && e == 0; i += 1) {
        if (env[i][0] == '\0') {
            continue;
        }
        all[k] = (entry){zx_w_wide(env[i]), i};
        if (all[k].s == NULL) {
            e = zx_errno();
        } else {
            k += 1;
        }
    }
    text t = {0};
    if (e == 0) {
        qsort(all, k, sizeof *all, compare_entries);
        for (size_t i = 0; i < k; i += 1) {
            if (i + 1 == k || compare_names(all[i].s, all[i + 1].s) != 0) {
                add(&t, all[i].s, wcslen(all[i].s) + 1);
            }
        }
        /* Two zeros end an empty one too. */
        add(&t, L"\0", 2);
        e = t.no_memory ? ENOMEM : 0;
    }
    for (size_t i = 0; i < k; i += 1) {
        free(all[i].s);
    }
    free(all);
    if (e != 0) {
        free(t.at);
        return e;
    }
    *to = t.at;
    return 0;
}

/* ---------------------------------------------------------- processes */

/* The programs that were started and that nobody has waited for to the end. Windows gives the
 * number of a program to another one as soon as nobody has it open. */
typedef struct child {
    struct child *next;
    DWORD pid;
    HANDLE h;
} child;
static child *children;
static SRWLOCK children_lock = SRWLOCK_INIT;

enum { IO_SAME, IO_NONE, IO_PIPE };

typedef struct launch {
    /* As the caller wrote them, ending with NULL. */
    wchar_t **words;
    wchar_t *env, *dir;
    STARTUPINFOEXW with;
    bool inherits;
    PROCESS_INFORMATION made;
} launch;

/* An absolute path with `\`. */
static wchar_t *whole_path(const wchar_t *w) {
    DWORD room = GetFullPathNameW(w, 0, NULL, NULL);
    wchar_t *whole = room != 0 ? malloc(room * sizeof *whole) : NULL;
    DWORD k = whole != NULL ? GetFullPathNameW(w, room, whole, NULL) : 0;
    if (k == 0 || k >= room) {
        free(whole);
        return NULL;
    }
    return whole;
}

static wchar_t *system_file(const wchar_t *name) {
    text t = {0};
    wchar_t dir[MAX_PATH];
    UINT n = GetSystemDirectoryW(dir, MAX_PATH);
    if (n == 0 || n >= MAX_PATH) {
        return NULL;
    }
    add(&t, dir, n);
    add(&t, L"\\", 1);
    add(&t, name, wcslen(name) + 1);
    if (t.no_memory) {
        free(t.at);
        return NULL;
    }
    return t.at;
}

/* Whether a program that starts in `dir`, or where we are, starts at a share or in a path with a
 * prefix. cmd.exe can't, and goes on in the directory of Windows instead. */
static int starts_at_share(const wchar_t *dir, bool *share) {
    wchar_t *w = whole_path(dir != NULL ? dir : L".");
    if (w == NULL) {
        return ENOMEM;
    }
    *share = w[0] == L'\\' && w[1] == L'\\';
    free(w);
    return 0;
}

/* What `file` is started with. For a script `*shell` is the program to start instead: the
 * cmd.exe of the system, and not what a variable says. */
static int command_line(const launch *l, const wchar_t *file, text *t, wchar_t **shell) {
    if (ending_of(file, wcslen(file)) != SCRIPT) {
        /* In the first word nothing can stand for a `"`. */
        if (wcschr(l->words[0], L'"') != NULL) {
            return EINVAL;
        }
        add(t, L"\"", 1);
        add_text(t, l->words[0]);
        add(t, L"\"", 1);
        for (size_t i = 1; l->words[i] != NULL; i += 1) {
            add(t, L" ", 1);
            add_arg(t, l->words[i]);
        }
        add(t, L"", 1);
        return t->no_memory ? ENOMEM : t->n > 32767 ? E2BIG : 0;
    }
    bool safe = is_safe(file);
    for (size_t i = 1; l->words[i] != NULL; i += 1) {
        safe = safe && is_safe(l->words[i]);
    }
    if (!safe) {
        return EINVAL;
    }
    if (file[0] == L'\\' && file[1] == L'\\' && file[2] == L'?') {
        /* It knows no long paths. */
        return ENAMETOOLONG;
    }
    bool share;
    int e = starts_at_share(l->dir, &share);
    if (e != 0 || share) {
        return e != 0 ? e : ENOTSUP;
    }
    *shell = system_file(L"cmd.exe");
    /* Without what the user has it run each time, and `!` is an ordinary character. */
    add_text(t, L"cmd.exe /e:ON /v:OFF /d /c \"\"");
    add_text(t, file);
    add(t, L"\"", 1);
    for (size_t i = 1; l->words[i] != NULL; i += 1) {
        add(t, L" ", 1);
        add_script_arg(t, l->words[i]);
    }
    add(t, L"\"", 2);
    /* Of a longer one it would only say so, and end with 1. */
    return *shell == NULL || t->no_memory ? ENOMEM : t->n > 8191 ? E2BIG : 0;
}

/* Starts the program in the file `path`; ENOENT: it isn't there. */
static int start_file(launch *l, const char *path) {
    wchar_t *w = zx_w_path(path);
    if (w == NULL) {
        return zx_errno();
    }
    DWORD a = GetFileAttributesW(w);
    int e = a == INVALID_FILE_ATTRIBUTES ? last_error() : a & FILE_ATTRIBUTE_DIRECTORY ? EACCES : 0;
    wchar_t *file = e == 0 ? whole_path(w) : NULL;
    free(w);
    if (e != 0 || file == NULL) {
        return e != 0 ? e : ENOMEM;
    }
    text line = {0};
    wchar_t *shell = NULL;
    e = command_line(l, file, &line, &shell);
    if (e == 0) {
        DWORD how = CREATE_UNICODE_ENVIRONMENT |
                    (l->with.lpAttributeList != NULL ? EXTENDED_STARTUPINFO_PRESENT : 0);
        bool ok = CreateProcessW(shell != NULL ? shell : file, line.at, NULL, NULL, l->inherits,
                                 how, l->env, l->dir, &l->with.StartupInfo, &l->made);
        e = ok ? 0 : last_error();
    }
    free(shell);
    free(line.at);
    free(file);
    return e;
}

/* `a` and `b` joined with `c` after them, in new memory. */
static char *joined(const char *a, size_t n, const char *b, const char *c) {
    size_t k = strlen(b), m = strlen(c);
    char *s = malloc(n + 1 + k + m + 1);
    if (s != NULL) {
        memcpy(s, a, n);
        size_t at = n;
        if (n > 0) {
            s[at++] = '/';
        }
        memcpy(s + at, b, k);
        memcpy(s + at + k, c, m + 1);
    }
    return s;
}

static bool is_cut(char c) { return c == '/' || c == '\\'; }

/* Whether it means the same wherever we are: `C:/...` or `//server/...`. */
static bool is_absolute(const char *s, size_t n) {
    return (n > 2 && s[1] == ':' && is_cut(s[2])) || (n > 1 && is_cut(s[0]) && is_cut(s[1]));
}

/* Starts `name` in the directory `at`, which may be "". The `.exe` can be left out: a name with
 * a dot may already have its ending, so it is tried first as it is, and one without it last.
 * `found`: from `PATH`, where a file without an ending is a script for another system. */
static int start_in(launch *l, const char *at, size_t n, const char *name, bool found) {
    const char *base = name;
    for (const char *s = name; *s != '\0'; s += 1) {
        base = is_cut(*s) ? s + 1 : base;
    }
    bool dot = strchr(base, '.') != NULL;
    int e = ENOENT;
    for (int i = 0; i < 2 && e == ENOENT; i += 1) {
        bool plain = dot == (i == 0);
        if (plain && !dot && found) {
            break;
        }
        char *path = joined(at, n, name, plain ? "" : ".exe");
        e = path != NULL ? start_file(l, path) : ENOMEM;
        free(path);
    }
    return e;
}

/* The directories to search: those of the new program. NULL: ENOMEM. */
static char *path_of(char **env) {
    if (env != NULL) {
        const char *at = NULL;
        for (char **v = env; *v != NULL; v += 1) {
            at = _strnicmp(*v, "PATH=", 5) == 0 ? *v + 5 : at;
        }
        if (at != NULL) {
            return strdup(at);
        }
    } else {
        DWORD room = GetEnvironmentVariableW(L"PATH", NULL, 0);
        wchar_t *w = room != 0 ? malloc(room * sizeof *w) : NULL;
        if (room != 0 && w == NULL) {
            return NULL;
        }
        if (w != NULL) {
            DWORD k = GetEnvironmentVariableW(L"PATH", w, room);
            char *s = k < room ? utf8_of(w) : NULL;
            free(w);
            return s;
        }
    }
    wchar_t *w = system_file(L"");
    char *s = w != NULL ? utf8_of(w) : NULL;
    free(w);
    return s;
}

/* Finds the program `name` and starts it. */
static int start_named(launch *l, const char *name, char **env, const char *dir) {
    if (name[0] == '\0') {
        return ENOENT;
    }
    if (strpbrk(name, "/\\:") != NULL) {
        /* It is meant from where the program starts, as elsewhere. */
        bool from_dir = dir != NULL && !is_absolute(name, strlen(name)) && !is_cut(name[0]) &&
                        name[1] != ':';
        return start_in(l, from_dir ? dir : "", from_dir ? strlen(dir) : 0, name, false);
    }
    char *path = path_of(env);
    if (path == NULL) {
        return ENOMEM;
    }
    bool denied = false;
    int e = ENOENT;
    for (char *at = path; *at != '\0';) {
        /* A `;` between quotes belongs to the name; the quotes don't. */
        bool held = false;
        size_t n = 0;
        char *s = at;
        for (; *s != '\0' && (held || *s != ';'); s += 1) {
            if (*s == '"') {
                held = !held;
            } else {
                at[n++] = *s;
            }
        }
        /* The directory we are in, or one below it, is never searched: anybody may have put a
         * program there. An empty entry stands for it too. */
        if (is_absolute(at, n)) {
            e = start_in(l, at, n, name, true);
            denied = denied || e == EACCES;
            if (e != ENOENT && e != ENOTDIR && e != EACCES && e != ENAMETOOLONG) {
                break;
            }
        }
        at = *s != '\0' ? s + 1 : s;
    }
    free(path);
    bool none = e == ENOENT || e == ENOTDIR || e == ENAMETOOLONG;
    return none ? denied ? EACCES : ENOENT : e;
}

/* The directory that a program starts in. */
static int dir_of(const char *dir, wchar_t **to) {
    wchar_t *w = dir[0] != '\0' ? zx_w_wide(dir) : NULL;
    if (w == NULL) {
        return dir[0] != '\0' ? zx_errno() : ENOENT;
    }
    wchar_t *whole = whole_path(w);
    free(w);
    if (whole == NULL) {
        return last_error();
    }
    int e = ENAMETOOLONG;
    /* Longer ones the system refuses here, in every form. */
    if (wcslen(whole) < MAX_PATH - 1) {
        DWORD a = GetFileAttributesW(whole);
        bool is_dir = (a & FILE_ATTRIBUTE_DIRECTORY) != 0;
        e = a == INVALID_FILE_ATTRIBUTES ? last_error() : is_dir ? 0 : ENOTDIR;
    }
    if (e != 0) {
        free(whole);
        return e;
    }
    *to = whole;
    return 0;
}

/* What the new program gets as its stream `i`: `*its` is a new handle, or NULL if this program
 * has none either. */
static int stream_of(int i, int32_t how, HANDLE *its, HANDLE *ours) {
    if (how == IO_PIPE) {
        return pipe_of(i != 0, ours, its);
    }
    if (how == IO_NONE) {
        HANDLE h = CreateFileW(L"NUL", i == 0 ? GENERIC_READ : GENERIC_WRITE,
                               FILE_SHARE_READ | FILE_SHARE_WRITE, NULL, OPEN_EXISTING, 0, NULL);
        *its = h != INVALID_HANDLE_VALUE ? h : NULL;
        return h != INVALID_HANDLE_VALUE ? 0 : last_error();
    }
    zx_w_file f;
    if (!zx_w_get(i, &f)) {
        return 0;
    }
    HANDLE me = GetCurrentProcess();
    return DuplicateHandle(me, f.h, me, its, 0, FALSE, DUPLICATE_SAME_ACCESS) ? 0 : last_error();
}

/* A new program gets these handles and no others, not even one that C code opened to be
 * inherited. `list` is used until the program is started. */
static int name_handles(launch *l, HANDLE its[3], HANDLE list[3]) {
    STARTUPINFOW *s = &l->with.StartupInfo;
    s->cb = sizeof l->with;
    s->dwFlags = STARTF_USESTDHANDLES;
    s->hStdInput = its[0];
    s->hStdOutput = its[1];
    s->hStdError = its[2];
    size_t n = 0;
    for (int i = 0; i < 3; i += 1) {
        if (its[i] != NULL) {
            if (!SetHandleInformation(its[i], HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT)) {
                return last_error();
            }
            list[n++] = its[i];
        }
    }
    l->inherits = n > 0;
    if (n == 0) {
        s->cb = sizeof *s;
        return 0;
    }
    SIZE_T size = 0;
    InitializeProcThreadAttributeList(NULL, 1, 0, &size);
    LPPROC_THREAD_ATTRIBUTE_LIST a = malloc(size);
    if (a == NULL) {
        return ENOMEM;
    }
    if (!InitializeProcThreadAttributeList(a, 1, 0, &size)) {
        int e = last_error();
        free(a);
        return e;
    }
    l->with.lpAttributeList = a;
    return UpdateProcThreadAttribute(a, 0, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, list,
                                     n * sizeof *list, NULL, NULL)
               ? 0
               : last_error();
}

static void free_words(wchar_t **words) {
    for (size_t i = 0; words != NULL && words[i] != NULL; i += 1) {
        free(words[i]);
    }
    free(words);
}

static int wide_words(char **args, wchar_t ***to) {
    size_t n = 0;
    while (args[n] != NULL) {
        n += 1;
    }
    wchar_t **words = calloc(n + 1, sizeof *words);
    if (words == NULL) {
        return ENOMEM;
    }
    for (size_t i = 0; i < n; i += 1) {
        words[i] = zx_w_wide(args[i]);
        if (words[i] == NULL) {
            int e = zx_errno();
            free_words(words);
            return e;
        }
    }
    *to = words;
    return 0;
}

typedef struct start {
    int8_t **args, **env, *dir;
    int32_t *how, *ends, r;
} start;

static int32_t spawn_now(char **args, char **env, const char *dir, const int32_t *how,
                         int32_t *ends) {
    HANDLE its[3] = {NULL}, ours[3] = {NULL}, list[3];
    launch l = {0};
    child *c = malloc(sizeof *c);
    int e = c == NULL ? ENOMEM : wide_words(args, &l.words);
    /* First: even a second handle for a pipe waits for a read of the first one. */
    if (how[0] != IO_PIPE && how[0] != IO_NONE) {
        zx_in_shared();
    }
    for (int i = 0; i < 3; i += 1) {
        ends[i] = -1;
        e = e == 0 ? stream_of(i, how[i], &its[i], &ours[i]) : e;
    }
    e = e == 0 && dir != NULL ? dir_of(dir, &l.dir) : e;
    e = e == 0 && env != NULL ? env_block(env, &l.env) : e;
    /* Before the program is there: afterwards nothing may fail. */
    for (int i = 0; i < 3 && e == 0; i += 1) {
        if (ours[i] != NULL) {
            int32_t f = number_of(ours[i]);
            ours[i] = NULL;
            ends[i] = f < 0 ? -1 : f;
            e = f < 0 ? -f : 0;
        }
    }
    e = e == 0 ? name_handles(&l, its, list) : e;
    if (e == 0) {
        /* What was printed earlier comes out first. */
        zx_out_flush();
        /* Nobody changes the environment meanwhile. */
        zx_env_lock(true);
        e = start_named(&l, args[0], env, dir);
        zx_env_lock(false);
    }
    int32_t pid = 0;
    if (e == 0) {
        CloseHandle(l.made.hThread);
        pid = (int32_t)l.made.dwProcessId;
        AcquireSRWLockExclusive(&children_lock);
        *c = (child){children, l.made.dwProcessId, l.made.hProcess};
        children = c;
        ReleaseSRWLockExclusive(&children_lock);
        c = NULL;
    }
    if (l.with.lpAttributeList != NULL) {
        DeleteProcThreadAttributeList(l.with.lpAttributeList);
        free(l.with.lpAttributeList);
    }
    for (int i = 0; i < 3; i += 1) {
        close_handle(its[i]);
        close_handle(ours[i]);
        if (e != 0 && ends[i] >= 0) {
            zx_w_close(ends[i]);
            ends[i] = -1;
        }
    }
    free_words(l.words);
    free(l.dir);
    free(l.env);
    free(c);
    return e != 0 ? -e : pid;
}

static void start_now(void *arg) {
    start *s = arg;
    s->r = spawn_now((char **)s->args, (char **)s->env, (const char *)s->dir, s->how, s->ends);
}

/* Starts a program. `ends` gets our ends of the pipes, or -1. */
int32_t zx_os_spawn(int8_t **args, int8_t **env, int8_t *dir, int32_t *how, int32_t *ends) {
    start s = {args, env, dir, how, ends, 0};
    zx_away(start_now, &s);
    return s.r;
}

/* What `zx_os_kill` ends a program with: 128 plus the number of SIGKILL, as elsewhere. */
#define KILLED (128 + 9)

/* The code of a program that ended by itself is returned whole, up to 32 bits without a sign.
 * If an error or Ctrl+C ended it, the system gives the number of the error: that becomes what
 * the same end looks like elsewhere. */
static int64_t code_of(DWORD code) {
    switch (code) {
    case STATUS_CONTROL_C_EXIT:
        return 128 + 2; /* SIGINT */
    case STATUS_ILLEGAL_INSTRUCTION:
    case STATUS_PRIVILEGED_INSTRUCTION:
        return 128 + 4; /* SIGILL */
    case 0xC0000409: /* `__fastfail`, which is how `abort` ends in newer C libraries. */
        return 128 + 6; /* SIGABRT */
    case STATUS_INTEGER_DIVIDE_BY_ZERO:
    case STATUS_INTEGER_OVERFLOW:
    case STATUS_FLOAT_DENORMAL_OPERAND:
    case STATUS_FLOAT_DIVIDE_BY_ZERO:
    case STATUS_FLOAT_INEXACT_RESULT:
    case STATUS_FLOAT_INVALID_OPERATION:
    case STATUS_FLOAT_OVERFLOW:
    case STATUS_FLOAT_STACK_CHECK:
    case STATUS_FLOAT_UNDERFLOW:
        return 128 + 8; /* SIGFPE */
    case STATUS_ACCESS_VIOLATION:
    case STATUS_IN_PAGE_ERROR:
    case STATUS_STACK_OVERFLOW:
    case STATUS_GUARD_PAGE_VIOLATION:
        return 128 + 11; /* SIGSEGV */
    default:
        return (int64_t)code;
    }
}

static child **find_child(int32_t pid) {
    child **p = &children;
    while (*p != NULL && (*p)->pid != (DWORD)pid) {
        p = &(*p)->next;
    }
    return p;
}

/* The exit code, after which the program is forgotten; -1: it is still running; -1 minus an
 * `errno`. */
static int64_t ask_child(int32_t pid) {
    int64_t r = -1;
    AcquireSRWLockExclusive(&children_lock);
    child **p = find_child(pid), *c = *p;
    if (c == NULL) {
        r = -1 - (int64_t)ECHILD;
    } else {
        DWORD code, w = WaitForSingleObject(c->h, 0);
        if (w == WAIT_FAILED || (w == WAIT_OBJECT_0 && !GetExitCodeProcess(c->h, &code))) {
            r = -1 - (int64_t)last_error();
        } else if (w == WAIT_OBJECT_0) {
            r = code_of(code);
            *p = c->next;
            CloseHandle(c->h);
            free(c);
        }
    }
    ReleaseSRWLockExclusive(&children_lock);
    return r;
}

/* The exit code, or 128 plus the number of the signal that ended it. With `now` it
 * doesn't wait: -1 if the program is still running. */
int64_t zx_os_wait(int32_t pid, bool now) {
    for (int64_t ns = FIRST_PAUSE;; ns = longer(ns)) {
        int64_t r = ask_child(pid);
        if (r != -1 || now) {
            return r;
        }
        if (!zx_pause(ns)) {
            /* There is only this thread, so nobody else forgets the program. */
            AcquireSRWLockShared(&children_lock);
            child *c = *find_child(pid);
            HANDLE h = c != NULL ? c->h : NULL;
            ReleaseSRWLockShared(&children_lock);
            if (h != NULL) {
                WaitForSingleObject(h, INFINITE);
            }
        }
    }
}

int32_t zx_os_kill(int32_t pid) {
    int32_t r = -ESRCH;
    AcquireSRWLockShared(&children_lock);
    child *c = *find_child(pid);
    if (c != NULL) {
        DWORD code;
        r = TerminateProcess(c->h, KILLED) ? 0 : -last_error();
        /* One that has ended, or is about to, can't be ended: elsewhere that is no error. */
        if (r != 0 && (WaitForSingleObject(c->h, 0) == WAIT_OBJECT_0 ||
                       (GetExitCodeProcess(c->h, &code) && code != STILL_ACTIVE))) {
            r = 0;
        }
    }
    ReleaseSRWLockShared(&children_lock);
    return r;
}

int32_t zx_os_pid(void) {
    return (int32_t)GetCurrentProcessId();
}

_Noreturn void zx_os_exit(int32_t code) {
    zx_test_quits(code);
    zx_call_at_exit();
    _exit(zx_out_end(code));
}

/* Waits until one of two pipes (negative: none) can be read: 1, 2 or 3. */
int32_t zx_os_ready(int32_t a, int32_t b) {
    for (;;) {
        int32_t fds[2];
        uint32_t seen[2];
        int n = 0;
        for (int i = 0; i < 2; i += 1) {
            int32_t f = i == 0 ? a : b;
            if (f >= 0) {
                seen[n] = zx_look(f, ZX_IN);
                fds[n++] = f;
            }
        }
        struct pollfd p[2] = {{.fd = (SOCKET)(intptr_t)a, .events = POLLIN},
                              {.fd = (SOCKET)(intptr_t)b, .events = POLLIN}};
        int r = zx_w_poll(p, 2, 0);
        if (r != 0) {
            return r < 0 ? -zx_errno() : (p[0].revents != 0) | (p[1].revents != 0) << 1;
        }
        r = zx_ready_any(fds, seen, n, ZX_IN, INT64_MAX);
        if (r == ZX_LEAVES) {
            zx_leave_now();
        } else if (r < 0) {
            return r;
        }
    }
}

/* Waits a little for room in a pipe. How much of it is free can't be known for sure: the
 * system counts what the other side asks for as taken. So whoever waits for the pipe may be told
 * too early or not at all, and this never relies on it for long. */
static void wait_for_room(int32_t file, uint32_t seen, int64_t ns) {
    int32_t r = zx_ready(file, ZX_OUT, seen, zx_steady_ns() + LONGEST_PAUSE);
    if (r == ZX_LEAVES) {
        zx_leave_now();
    } else if (r != -ETIMEDOUT && !zx_pause(ns)) {
        zx_w_nanosleep(&(struct timespec){.tv_nsec = (long)ns}, NULL);
    }
}

/* Writes to a pipe. One that nobody reads is an error. */
ptrdiff_t zx_os_write_pipe(int32_t file, uint8_t *from, size_t n) {
    for (int64_t ns = FIRST_PAUSE;; ns = longer(ns)) {
        uint32_t seen = zx_look(file, ZX_OUT);
        zx_w_file f;
        if (!zx_w_get(file, &f)) {
            return -zx_errno();
        }
        if (n == 0) {
            /* The other side would take it for the end. */
            return 0;
        }
        ptrdiff_t k = write_pipe(f.h, from, n);
        if (k != -EAGAIN) {
            return k;
        }
        wait_for_room(file, seen, ns);
    }
}

/* -------------------------------------------------------- environment */

/* Sets the variable in the list and for the system, from which new programs get it. */
static int set_env(const char *name, const char *value, bool over) {
    size_t k = strlen(name), v = strlen(value), n = 0, at = SIZE_MAX;
    for (; _environ != NULL && _environ[n] != NULL; n += 1) {
        if (at == SIZE_MAX && _strnicmp(_environ[n], name, k) == 0 && _environ[n][k] == '=') {
            at = n;
        }
    }
    if (at != SIZE_MAX && !over) {
        return 0;
    }
    char *s = malloc(k + v + 2);
    wchar_t *wide_name = zx_w_wide(name), *wide_value = zx_w_wide(value);
    char **list = at == SIZE_MAX ? realloc(_environ, (n + 2) * sizeof *list) : _environ;
    bool ok = s != NULL && wide_name != NULL && wide_value != NULL && list != NULL;
    if (list != NULL) {
        _environ = list;
    }
    ok = ok && SetEnvironmentVariableW(wide_name, wide_value);
    if (ok) {
        memcpy(s, name, k);
        s[k] = '=';
        memcpy(s + k + 1, value, v + 1);
        if (at == SIZE_MAX) {
            list[n] = s;
            list[n + 1] = NULL;
        } else {
            free(list[at]);
            list[at] = s;
        }
    } else {
        free(s);
    }
    free(wide_name);
    free(wide_value);
    return ok ? 0 : -1;
}

/* `setenv`, for whoever holds `zx_env_lock`. ZEX_RT_CHAOS does what it does in zex_os.c. */
int32_t zx_os_set_env(const int8_t *name, const int8_t *value, int32_t over) {
    static uint64_t dice;
    const char *seed = getenv("ZEX_RT_CHAOS");
    if (seed != NULL && atoi(seed) != 0) {
        dice = (dice + (uint64_t)atoi(seed)) * 0x9E3779B97F4A7C15ULL + 1;
        if (dice >> 62 == 0) {
            static char *none[] = {"ZEX_LIST_CHANGES=1", NULL};
            char **all = _environ;
            _environ = none;
            zx_w_nanosleep(&(struct timespec){.tv_nsec = (long)(dice >> 45 & 0x1FFFF)}, NULL);
            _environ = all;
        }
    }
    return set_env((const char *)name, (const char *)value, over != 0);
}

int8_t **zx_os_environ(void) {
    static char *none[] = {NULL};
    return (int8_t **)(_environ != NULL ? _environ : none);
}

/* What the system knows about the user, for a program that was started without `USERPROFILE`.
 * The function is in a library that few programs need. */
static ptrdiff_t home_of_user(uint8_t *to, size_t n) {
    typedef BOOL(WINAPI * profile_dir)(HANDLE, LPWSTR, LPDWORD);
    HMODULE lib = LoadLibraryExW(L"userenv.dll", NULL, LOAD_LIBRARY_SEARCH_SYSTEM32);
    if (lib == NULL) {
        return -last_error();
    }
    profile_dir f = (profile_dir)(void *)GetProcAddress(lib, "GetUserProfileDirectoryW");
    HANDLE t;
    ptrdiff_t r = 0;
    if (f != NULL && OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &t)) {
        wchar_t dir[1024];
        DWORD room = sizeof dir / sizeof *dir;
        r = f(t, dir, &room) ? give_path(dir, to, n) : -last_error();
        CloseHandle(t);
    }
    FreeLibrary(lib);
    return r;
}

ptrdiff_t zx_os_home(uint8_t *to, size_t n) {
    wchar_t dir[4096];
    DWORD k = GetEnvironmentVariableW(L"USERPROFILE", dir, sizeof dir / sizeof *dir);
    return k > 0 && k < sizeof dir / sizeof *dir ? give_path(dir, to, n) : home_of_user(to, n);
}

ptrdiff_t zx_os_exe(uint8_t *to, size_t n) {
    /* The longest path there is. The system doesn't say how much it needs. */
    const DWORD room = 32768;
    wchar_t *w = malloc(room * sizeof *w);
    if (w == NULL) {
        return -ENOMEM;
    }
    DWORD k = GetModuleFileNameW(NULL, w, room);
    ptrdiff_t r = k == 0 ? -last_error() : k == room ? -ENAMETOOLONG : give_path(w, to, n);
    free(w);
    return r;
}
