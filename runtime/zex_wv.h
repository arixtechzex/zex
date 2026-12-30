/* The bridge of `std.ui.webview`: a window with the
 * system's webview, for a program that is in charge of
 * everything the page asks for.
 *
 * Every function here runs on the main thread only and aborts if called from
 * another one: the program is built as a single thread (`ZX_ONE_THREAD`),
 * and AppKit wants its main thread.
 *
 * What the page sends is attacker-controlled data. The bridge only lets through a
 * call of a command the program declared before `zx_wv_run`, from the main frame of
 * the app's own pages, with an argument that is a string of at most `ZX_WV_MAX_ARG`
 * bytes of UTF-8. Whether that string is JSON is checked by the program. Nothing the
 * program gives the bridge becomes code in the page. */
#ifndef ZEX_WV_H
#define ZEX_WV_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* The most bytes in an argument, a reply or the data of an event. */
#define ZX_WV_MAX_ARG (1 << 20)
/* The most calls that may be waiting for their reply at once. */
#define ZX_WV_MAX_PENDING 64

/* Flags of `zx_wv_new`. */
#define ZX_WV_INSPECTABLE 1 /* Web Inspector: debug builds only */
#define ZX_WV_HIDDEN 2      /* no window on the screen, no focus taken: tests */

/* A file of the app's pages. The table is sorted by `path`, has no duplicate paths,
 * and lives as long as the program (it is generated as constants). */
typedef struct zx_wv_asset {
    const char *path; /* "index.html", "js/app.js": no leading "/" */
    const char *mime; /* "text/html; charset=utf-8" */
    const uint8_t *data;
    int64_t len;
} zx_wv_asset;

typedef struct zx_wv zx_wv;

/* The program's side of a call: `name` and `arg` are valid until it returns. It
 * answers with `zx_wv_reply`, now or later. It returns 0, or 1 to stop the window:
 * `zx_wv_run` then returns 1 (the program panicked). */
typedef int32_t (*zx_wv_on_call)(void *cx, uint64_t call, const uint8_t *name, int64_t name_len,
                                 const uint8_t *arg, int64_t arg_len);

/* What opens an address outside the app; by default the
 * system's browser. For tests. */
typedef void (*zx_wv_opener)(void *cx, const char *url);

/* A window. NULL if the title isn't UTF-8 or the size isn't 1..16384. */
zx_wv *zx_wv_new(const uint8_t *title, int64_t title_len, int32_t width, int32_t height,
                 int32_t flags);

/* Declares a command. Returns 0, or -1 if the name doesn't match
 * `[a-z][a-z0-9_]{0,63}`, -2 if it was already declared, -3 once
 * `zx_wv_run` has begun. */
int32_t zx_wv_command(zx_wv *w, const uint8_t *name, int64_t len);

/* The app's pages. Returns 0, or -1 if the table isn't sorted or a path isn't one the
 * scheme can ask for, -3 once `zx_wv_run` has begun. */
int32_t zx_wv_assets(zx_wv *w, const zx_wv_asset *table, int64_t n);

/* An address that a link the user clicks may open in the system's browser:
 * `https://host[:port][/path]`. Returns 0, or -1 if it isn't one. */
int32_t zx_wv_allow_open(zx_wv *w, const uint8_t *url, int64_t len);

/* Hosts that `connect-src` and `img-src` add to the policy of the pages:
 * `https://host[:port]`. Returns 0, or -1. */
int32_t zx_wv_allow_connect(zx_wv *w, const uint8_t *origin, int64_t len);
int32_t zx_wv_allow_img(zx_wv *w, const uint8_t *origin, int64_t len);

/* The page to show first, a path from the table. Returns 0, or -1
 * if the path isn't in it. */
int32_t zx_wv_load(zx_wv *w, const uint8_t *path, int64_t len);

/* Shows the window and runs until it is closed (0), until `zx_wv_quit` (0) or until
 * `on_call` asks to stop (1); -3 if it already ran or another one is running; -4 if
 * the content blocker couldn't be created (nothing was loaded). */
int32_t zx_wv_run(zx_wv *w, zx_wv_on_call on_call, void *cx);

/* Answers a call: `ok` 1 with a string of JSON, 0 with an error message. Returns 0,
 * or -1 if the call isn't waiting, -2 if the string isn't UTF-8 or is too long: the
 * call then fails with a message from the bridge. */
int32_t zx_wv_reply(zx_wv *w, uint64_t call, int32_t ok, const uint8_t *text, int64_t len);

/* Sends an event to the page (`zex.on(name, f)`). The data is a string of JSON that
 * arrives as a value, never as code. Returns 0, or -1 for a bad name, -2 for data
 * that isn't UTF-8 or is too long, -3 if the window isn't running. */
int32_t zx_wv_emit(zx_wv *w, const uint8_t *name, int64_t name_len, const uint8_t *data,
                   int64_t data_len);

/* Makes `zx_wv_run` return. */
void zx_wv_quit(zx_wv *w);

/* Frees the window. Not while it is running. */
void zx_wv_free(zx_wv *w);

void zx_wv_set_opener(zx_wv *w, zx_wv_opener f, void *cx);

/* Parts that tests reach directly; the bridge uses them on every request. */

/* The path that a request for `zex-app://app/<p>` asks for: `p` is the path of
 * the address as it arrived, with `%` escapes. It is decoded once into `out`
 * (`cap` bytes), and must then be `[A-Za-z0-9._/-]+` with no empty, `.` or `..`
 * part. Returns its length, or -1. */
int64_t zx_wv_path(const char *p, char *out, int64_t cap);

/* Whether `url` may be opened outside, going by the list of `zx_wv_allow_open`. */
int32_t zx_wv_open_allowed(zx_wv *w, const char *url);

/* The way into the program that the message handler takes; tests call it from
 * another thread to see that it aborts. */
void zx_wv_enter(zx_wv *w);

/* How many connections of the webview reached the sink since the
 * last call (it accepts and closes them); -1 if there is none
 * (before macOS 14). For tests. */
int32_t zx_wv_sink_count(zx_wv *w);

#ifdef __cplusplus
}
#endif

#endif
