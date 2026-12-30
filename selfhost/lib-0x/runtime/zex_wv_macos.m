/* The bridge of `std.ui.webview` on macOS: AppKit and WKWebView. The rules it
 * keeps are in zex_wv.h and docs/M6-PLAN.md §1. Built with ARC, and only into
 * programs that reach `std.ui.webview`. */
#import <Cocoa/Cocoa.h>
#import <Network/Network.h>
#import <WebKit/WebKit.h>
#include <objc/message.h>

#include <netinet/in.h>
#include <sys/socket.h>
#include <unistd.h>

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "zex_wv.h"

static NSString *const SCHEME = @"zex-app";
static NSString *const HOST = @"app";

/* The page's way to the program. It is the only script the bridge puts in the
 * page, it holds no text of the program, and it is the same for every app:
 * `zex.<name>(x)` sends `{n: name, a: JSON of x}` and gives a promise of the
 * reply; `zex.on(name, f)` takes events. A command that was not declared is
 * refused on the native side. */
static NSString *const PAGE_SCRIPT = @"(() => {\n"
    "  \"use strict\";\n"
    "  const m = window.webkit && window.webkit.messageHandlers;\n"
    "  const h = m && m.zex;\n"
    "  if (!h) return;\n"
    "  const post = h.postMessage.bind(h);\n"
    "  const parse = JSON.parse, text = JSON.stringify;\n"
    "  const on = new Map();\n"
    "  const base = Object.freeze(Object.assign(Object.create(null), {\n"
    "    on: (e, f) => {\n"
    "      if (typeof e !== \"string\" || typeof f !== \"function\") throw new TypeError(\"zex.on(name, f)\");\n"
    "      on.set(e, f);\n"
    "    },\n"
    "    __emit: (e, d) => { const f = on.get(e); if (f) f(parse(d)); },\n"
    "  }));\n"
    "  const call = (n) => (x) => post({ n: n, a: text(x === undefined ? null : x) })\n"
    "    .then((r) => parse(r), (e) => { throw new Error(e instanceof Error ? e.message : String(e)); });\n"
    "  const zex = new Proxy(base, {\n"
    "    get: (t, k) => (k in t ? t[k] : typeof k === \"string\" && k !== \"then\" ? call(k) : undefined),\n"
    "    set: () => false,\n"
    "    defineProperty: () => false,\n"
    "    deleteProperty: () => false,\n"
    "  });\n"
    "  Object.defineProperty(window, \"zex\", { value: zex, writable: false, configurable: false, enumerable: true });\n"
    "})();\n";

/* WebRTC reaches the network below the loader of WebKit: no content rule,
 * no CSP and no proxy sees its UDP and TCP. It is turned off in the
 * preferences (see `no_rtc`); this script, put in every frame before any
 * script of the page, takes away its names as well, for a WebKit where that
 * preference is not found. */
static NSString *const NO_RTC_SCRIPT = @"(() => {\n"
    "  for (const k of Object.getOwnPropertyNames(globalThis)) {\n"
    "    if (/^(webkit)?RTC/.test(k)) { try { delete globalThis[k]; } catch (e) {} }\n"
    "  }\n"
    "})();\n";

/* What `emit` runs: a constant. The name and the data are its arguments,
 * values of JavaScript, and never part of its text. */
static NSString *const EMIT_SCRIPT =
    @"const z = globalThis.zex; if (z && typeof z.__emit === \"function\") { z.__emit(e, d); }";

static void on_main(const char *what) {
    if (![NSThread isMainThread]) {
        fprintf(stderr, "abort: %s, called from a thread that is not the main one\n", what);
        fflush(stderr);
        abort();
    }
}

/* A text of the program, which must be UTF-8; nil when it is not. */
static NSString *text_of(const uint8_t *p, int64_t n, int64_t most) {
    if (n < 0 || n > most || (n > 0 && p == NULL)) {
        return nil;
    }
    return [[NSString alloc] initWithBytes:(n > 0 ? (const void *)p : "")
                                    length:(NSUInteger)n
                                  encoding:NSUTF8StringEncoding];
}

static bool command_name(NSString *s) {
    NSUInteger n = s.length;
    if (n == 0 || n > 64 || [s isEqualToString:@"on"]) {
        return false;
    }
    for (NSUInteger i = 0; i < n; i++) {
        unichar c = [s characterAtIndex:i];
        bool ok = (c >= 'a' && c <= 'z') || (i > 0 && ((c >= '0' && c <= '9') || c == '_'));
        if (!ok) {
            return false;
        }
    }
    return true;
}

static bool host_char(unichar c) {
    return (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9') ||
           c == '.' || c == '-';
}

static bool path_char(char c) {
    return (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9') ||
           c == '.' || c == '_' || c == '/' || c == '-';
}

/* `https://host[:port][/path]`, parsed. With `path` false, no path at all. */
static NSURLComponents *https_address(NSString *s, bool path) {
    if (s == nil) {
        return nil;
    }
    NSURLComponents *c = [NSURLComponents componentsWithString:s];
    if (c == nil || c.scheme == nil || [c.scheme caseInsensitiveCompare:@"https"] != NSOrderedSame ||
        c.user != nil || c.password != nil || c.percentEncodedQuery != nil ||
        c.percentEncodedFragment != nil) {
        return nil;
    }
    NSString *h = c.percentEncodedHost;
    if (h.length == 0 || h.length > 253) {
        return nil;
    }
    for (NSUInteger i = 0; i < h.length; i++) {
        if (!host_char([h characterAtIndex:i])) {
            return nil;
        }
    }
    if (c.port != nil && (c.port.integerValue < 1 || c.port.integerValue > 65535)) {
        return nil;
    }
    NSString *p = c.percentEncodedPath;
    if (!path && p.length > 0) {
        return nil;
    }
    if (p.length > 0) {
        if (![p hasPrefix:@"/"] || p.length > 1024) {
            return nil;
        }
        const char *b = p.UTF8String;
        for (size_t i = 0; b[i] != '\0'; i++) {
            if (!path_char(b[i])) {
                return nil;
            }
        }
    }
    return c;
}

static NSInteger port_of(NSURLComponents *c) {
    return c.port != nil ? c.port.integerValue : 443;
}

/* Whether `u` is an address of the app's own pages. */
static bool app_url(NSURL *u) {
    return u != nil && u.scheme != nil && [u.scheme caseInsensitiveCompare:SCHEME] == NSOrderedSame &&
           [u.host isEqualToString:HOST] && u.port == nil && u.user == nil && u.password == nil;
}

static bool app_origin(WKSecurityOrigin *o) {
    return o != nil && [o.protocol isEqualToString:SCHEME] && [o.host isEqualToString:HOST] &&
           o.port == 0;
}

int64_t zx_wv_path(const char *p, char *out, int64_t cap) {
    if (p == NULL || out == NULL || cap < 2) {
        return -1;
    }
    int64_t n = 0;
    for (size_t i = 0; p[i] != '\0'; i++) {
        char c = p[i];
        if (c == '%') {
            int v = 0;
            for (int k = 1; k <= 2; k++) {
                char h = p[i + (size_t)k];
                int d = h >= '0' && h <= '9'   ? h - '0'
                        : h >= 'a' && h <= 'f' ? h - 'a' + 10
                        : h >= 'A' && h <= 'F' ? h - 'A' + 10
                                               : -1;
                if (d < 0) {
                    return -1;
                }
                v = v * 16 + d;
            }
            i += 2;
            c = (char)v;
        }
        if (!path_char(c) || n + 1 >= cap) {
            return -1;
        }
        out[n++] = c;
    }
    out[n] = '\0';
    if (n == 0) {
        return -1;
    }
    /* No empty part (a leading or doubled "/"), no "." and no "..". */
    int64_t start = 0;
    for (int64_t i = 0; i <= n; i++) {
        if (i == n || out[i] == '/') {
            int64_t len = i - start;
            if (len == 0 || (len == 1 && out[start] == '.') ||
                (len == 2 && out[start] == '.' && out[start + 1] == '.')) {
                return -1;
            }
            start = i + 1;
        }
    }
    return n;
}

@class ZxWindow;

/* What WebKit holds strongly (the configuration keeps its handlers); the
 * window is reached through a weak reference, so that nothing goes round. */
@interface ZxHandler : NSObject <WKURLSchemeHandler, WKScriptMessageHandlerWithReply>
@property(nonatomic, weak) ZxWindow *owner;
@end

@interface ZxWindow
    : NSObject <WKNavigationDelegate, WKUIDelegate, NSWindowDelegate, NSApplicationDelegate> {
  @public
    NSString *title;
    int32_t width, height, flags;
    NSMutableSet<NSString *> *commands;
    const zx_wv_asset *assets;
    int64_t nassets;
    NSMutableArray<NSURLComponents *> *open_list;
    NSMutableArray<NSString *> *connect_list, *img_list;
    NSString *start;
    bool ran, running, stopped_by_program, failed;
    zx_wv_on_call on_call;
    void *cx;
    zx_wv_opener opener;
    void *opener_cx;
    uint64_t next_call;
    NSMutableDictionary<NSNumber *, void (^)(id, NSString *)> *pending;
    NSWindow *window;
    WKWebView *view;
    ZxHandler *handler;
    NSString *csp;
    int sink;
    /* The last click or key of the user in the window, which lets one link
     * be opened outside. */
    id monitor;
    NSTimeInterval gesture_at;
    bool gesture;
}
@end

static bool any_running;

static zx_wv *as_c(ZxWindow *w) {
    return (__bridge zx_wv *)w;
}

static ZxWindow *of_c(zx_wv *w) {
    if (w == NULL) {
        fputs("abort: no window\n", stderr);
        abort();
    }
    return (__bridge ZxWindow *)(void *)w;
}

static const zx_wv_asset *find_asset(ZxWindow *w, const char *path) {
    int64_t lo = 0, hi = w->nassets;
    while (lo < hi) {
        int64_t mid = lo + (hi - lo) / 2;
        int c = strcmp(w->assets[mid].path, path);
        if (c == 0) {
            return &w->assets[mid];
        }
        if (c < 0) {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    return NULL;
}

/* Stops the loop of events; `run` returns when the event that is handled now
 * is done. */
static void stop_loop(void) {
    [NSApp stop:nil];
    NSEvent *e = [NSEvent otherEventWithType:NSEventTypeApplicationDefined
                                    location:NSZeroPoint
                               modifierFlags:0
                                   timestamp:0
                                windowNumber:0
                                     context:nil
                                     subtype:0
                                       data1:0
                                       data2:0];
    [NSApp postEvent:e atStart:NO];
}

/* Every call still waiting is refused: WebKit wants each of its answers. */
static void refuse_pending(ZxWindow *w, NSString *why) {
    NSDictionary<NSNumber *, void (^)(id, NSString *)> *p = [w->pending copy];
    [w->pending removeAllObjects];
    for (NSNumber *k in p) {
        void (^reply)(id, NSString *) = p[k];
        reply(nil, why);
    }
}

/* Whether the user has just clicked in the window, or pressed Return, Enter
 * or the space bar: a link the page clicks by itself is never opened. One
 * gesture opens one link. */
static bool by_user(ZxWindow *w) {
    bool ok = w->gesture && NSProcessInfo.processInfo.systemUptime - w->gesture_at < 1.0;
    w->gesture = false;
    return ok;
}

static void open_outside(ZxWindow *w, NSURL *u) {
    if (w->opener != NULL) {
        w->opener(w->opener_cx, u.absoluteString.UTF8String);
    } else {
        [[NSWorkspace sharedWorkspace] openURL:u];
    }
}

void zx_wv_enter(zx_wv *w) {
    (void)w;
    on_main("the way from the page into the program");
}

@implementation ZxHandler

- (void)userContentController:(WKUserContentController *)uc
      didReceiveScriptMessage:(WKScriptMessage *)m
                 replyHandler:(void (^)(id, NSString *))reply {
    (void)uc;
    ZxWindow *w = self.owner;
    if (w == nil || !w->running || w->stopped_by_program) {
        reply(nil, @"zex: the window does not run");
        return;
    }
    if (!m.frameInfo.isMainFrame || !app_origin(m.frameInfo.securityOrigin) ||
        m.world != WKContentWorld.pageWorld) {
        reply(nil, @"zex: refused");
        return;
    }
    id body = m.body;
    if (![body isKindOfClass:[NSDictionary class]] || [body count] != 2) {
        reply(nil, @"zex: refused");
        return;
    }
    id n = body[@"n"], a = body[@"a"];
    if (![n isKindOfClass:[NSString class]] || ![a isKindOfClass:[NSString class]]) {
        reply(nil, @"zex: refused");
        return;
    }
    if (![w->commands containsObject:n]) {
        reply(nil, @"zex: no such command");
        return;
    }
    /* UTF-8 takes at least one byte per unit of UTF-16: a longer text is
     * refused before it is copied. */
    if (((NSString *)a).length > ZX_WV_MAX_ARG) {
        reply(nil, @"zex: the argument is not text or is too long");
        return;
    }
    NSData *ad = [a dataUsingEncoding:NSUTF8StringEncoding allowLossyConversion:NO];
    if (ad == nil || ad.length > ZX_WV_MAX_ARG) {
        reply(nil, @"zex: the argument is not text or is too long");
        return;
    }
    if (w->pending.count >= ZX_WV_MAX_PENDING) {
        reply(nil, @"zex: too many calls");
        return;
    }
    NSData *nd = [n dataUsingEncoding:NSUTF8StringEncoding];
    uint64_t id = ++w->next_call;
    w->pending[@(id)] = [reply copy];
    zx_wv_enter(as_c(w));
    int32_t r = w->on_call(w->cx, id, nd.bytes, (int64_t)nd.length, ad.bytes, (int64_t)ad.length);
    if (r != 0) {
        w->stopped_by_program = true;
        refuse_pending(w, @"zex: the program stopped");
        stop_loop();
    }
}

- (void)webView:(WKWebView *)v startURLSchemeTask:(id<WKURLSchemeTask>)task {
    (void)v;
    ZxWindow *w = self.owner;
    NSURLRequest *rq = task.request;
    NSURL *u = rq.URL;
    const zx_wv_asset *a = NULL;
    NSString *method = rq.HTTPMethod != nil ? rq.HTTPMethod : @"GET";
    if (w != nil && [method isEqualToString:@"GET"] && app_url(u)) {
        NSURLComponents *c = [NSURLComponents componentsWithURL:u resolvingAgainstBaseURL:NO];
        NSString *pe = c.percentEncodedPath;
        if (c != nil && c.percentEncodedQuery == nil && pe.length > 1 && pe.length < 1024 &&
            [pe hasPrefix:@"/"]) {
            char path[1024];
            if (zx_wv_path(pe.UTF8String + 1, path, sizeof path) > 0) {
                a = find_asset(w, path);
            }
        }
    }
    NSMutableDictionary *h = [@{
        @"Content-Security-Policy" : w != nil ? w->csp : @"default-src 'none'",
        @"X-Content-Type-Options" : @"nosniff",
        @"Cache-Control" : @"no-store",
    } mutableCopy];
    NSData *body;
    NSInteger status;
    if (a != NULL) {
        status = 200;
        h[@"Content-Type"] = [NSString stringWithUTF8String:a->mime];
        body = [NSData dataWithBytesNoCopy:(void *)a->data length:(NSUInteger)a->len freeWhenDone:NO];
    } else {
        status = 404;
        h[@"Content-Type"] = @"text/plain; charset=utf-8";
        body = [NSData data];
    }
    h[@"Content-Length"] = [NSString stringWithFormat:@"%lu", (unsigned long)body.length];
    NSHTTPURLResponse *r = [[NSHTTPURLResponse alloc] initWithURL:u
                                                       statusCode:status
                                                      HTTPVersion:@"HTTP/1.1"
                                                     headerFields:h];
    [task didReceiveResponse:r];
    [task didReceiveData:body];
    [task didFinish];
}

- (void)webView:(WKWebView *)v stopURLSchemeTask:(id<WKURLSchemeTask>)task {
    (void)v;
    (void)task;
}

@end

@implementation ZxWindow

- (void)webView:(WKWebView *)v
    decidePolicyForNavigationAction:(WKNavigationAction *)a
                    decisionHandler:(void (^)(WKNavigationActionPolicy))decide {
    (void)v;
    NSURL *u = a.request.URL;
    if (a.targetFrame != nil && a.targetFrame.isMainFrame && app_url(u)) {
        decide(WKNavigationActionPolicyAllow);
        return;
    }
    if (a.navigationType == WKNavigationTypeLinkActivated && a.sourceFrame.isMainFrame &&
        zx_wv_open_allowed(as_c(self), u.absoluteString.UTF8String) && by_user(self)) {
        open_outside(self, u);
    }
    decide(WKNavigationActionPolicyCancel);
}

- (void)webView:(WKWebView *)v
    decidePolicyForNavigationResponse:(WKNavigationResponse *)r
                      decisionHandler:(void (^)(WKNavigationResponsePolicy))decide {
    (void)v;
    decide(r.canShowMIMEType && app_url(r.response.URL) ? WKNavigationResponsePolicyAllow
                                                        : WKNavigationResponsePolicyCancel);
}

- (WKWebView *)webView:(WKWebView *)v
    createWebViewWithConfiguration:(WKWebViewConfiguration *)c
               forNavigationAction:(WKNavigationAction *)a
                    windowFeatures:(WKWindowFeatures *)f {
    (void)v;
    (void)c;
    (void)f;
    if (a.navigationType == WKNavigationTypeLinkActivated && a.sourceFrame.isMainFrame &&
        zx_wv_open_allowed(as_c(self), a.request.URL.absoluteString.UTF8String) && by_user(self)) {
        open_outside(self, a.request.URL);
    }
    return nil;
}

- (void)windowWillClose:(NSNotification *)n {
    (void)n;
    if (running) {
        stop_loop();
    }
}

/* The system asks the app to end (log out, the Quit of the menu): the loop
 * ends, and the program goes on after `run`, so that it cleans up. */
- (NSApplicationTerminateReply)applicationShouldTerminate:(NSApplication *)app {
    (void)app;
    if (running) {
        stop_loop();
    }
    return NSTerminateCancel;
}

- (void)zxQuit:(id)sender {
    (void)sender;
    if (running) {
        stop_loop();
    }
}

@end

static NSString *policy(ZxWindow *w) {
    NSString *img = [w->img_list componentsJoinedByString:@" "];
    NSString *con = [w->connect_list componentsJoinedByString:@" "];
    return [NSString
        stringWithFormat:@"default-src 'none'; script-src 'self'; style-src 'self'; "
                         @"img-src 'self' data:%@%@; font-src 'self'; connect-src 'self'%@%@; "
                         @"media-src 'self'; object-src 'none'; frame-src 'none'; "
                         @"child-src 'none'; worker-src 'self'; base-uri 'none'; "
                         @"form-action 'none'; frame-ancestors 'none'",
                         img.length > 0 ? @" " : @"", img, con.length > 0 ? @" " : @"", con];
}

static void menu(ZxWindow *w) {
    NSMenu *bar = [NSMenu new];
    NSMenuItem *app = [NSMenuItem new];
    [bar addItem:app];
    NSMenu *am = [NSMenu new];
    NSMenuItem *q = [am addItemWithTitle:@"Quit" action:@selector(zxQuit:) keyEquivalent:@"q"];
    q.target = w;
    app.submenu = am;
    NSMenuItem *edit = [NSMenuItem new];
    [bar addItem:edit];
    NSMenu *em = [[NSMenu alloc] initWithTitle:@"Edit"];
    [em addItemWithTitle:@"Undo" action:@selector(undo:) keyEquivalent:@"z"];
    [em addItemWithTitle:@"Redo" action:@selector(redo:) keyEquivalent:@"Z"];
    [em addItem:[NSMenuItem separatorItem]];
    [em addItemWithTitle:@"Cut" action:@selector(cut:) keyEquivalent:@"x"];
    [em addItemWithTitle:@"Copy" action:@selector(copy:) keyEquivalent:@"c"];
    [em addItemWithTitle:@"Paste" action:@selector(paste:) keyEquivalent:@"v"];
    [em addItemWithTitle:@"Select All" action:@selector(selectAll:) keyEquivalent:@"a"];
    edit.submenu = em;
    NSApp.mainMenu = bar;
}

zx_wv *zx_wv_new(const uint8_t *title, int64_t title_len, int32_t width, int32_t height,
                 int32_t flags) {
    on_main("zx_wv_new");
    NSString *t = text_of(title, title_len, 4096);
    if (t == nil || width < 1 || width > 16384 || height < 1 || height > 16384 ||
        (flags & ~(ZX_WV_INSPECTABLE | ZX_WV_HIDDEN)) != 0) {
        return NULL;
    }
    ZxWindow *w = [ZxWindow new];
    w->title = t;
    w->width = width;
    w->height = height;
    w->flags = flags;
    w->commands = [NSMutableSet new];
    w->open_list = [NSMutableArray new];
    w->connect_list = [NSMutableArray new];
    w->img_list = [NSMutableArray new];
    w->pending = [NSMutableDictionary new];
    w->sink = -1;
    return (__bridge_retained zx_wv *)w;
}

int32_t zx_wv_command(zx_wv *cw, const uint8_t *name, int64_t len) {
    on_main("zx_wv_command");
    ZxWindow *w = of_c(cw);
    if (w->ran) {
        return -3;
    }
    NSString *n = text_of(name, len, 64);
    if (n == nil || !command_name(n)) {
        return -1;
    }
    if ([w->commands containsObject:n]) {
        return -2;
    }
    [w->commands addObject:n];
    return 0;
}

int32_t zx_wv_assets(zx_wv *cw, const zx_wv_asset *table, int64_t n) {
    on_main("zx_wv_assets");
    ZxWindow *w = of_c(cw);
    if (w->ran) {
        return -3;
    }
    if (n < 0 || (n > 0 && table == NULL)) {
        return -1;
    }
    for (int64_t i = 0; i < n; i++) {
        const zx_wv_asset *a = &table[i];
        char p[1024];
        if (a->path == NULL || a->mime == NULL || a->len < 0 || (a->len > 0 && a->data == NULL) ||
            zx_wv_path(a->path, p, sizeof p) < 0 || strcmp(p, a->path) != 0 ||
            (i > 0 && strcmp(table[i - 1].path, a->path) >= 0)) {
            return -1;
        }
        for (const char *m = a->mime; *m != '\0'; m++) {
            if (*m < 0x20 || *m > 0x7e) {
                return -1;
            }
        }
    }
    w->assets = table;
    w->nassets = n;
    return 0;
}

static int32_t allow_host(zx_wv *cw, const uint8_t *s, int64_t len, bool img) {
    ZxWindow *w = of_c(cw);
    if (w->ran) {
        return -3;
    }
    NSURLComponents *c = https_address(text_of(s, len, 1024), false);
    if (c == nil) {
        return -1;
    }
    NSString *o = c.port != nil ? [NSString stringWithFormat:@"https://%@:%@", c.percentEncodedHost.lowercaseString, c.port]
                                : [NSString stringWithFormat:@"https://%@", c.percentEncodedHost.lowercaseString];
    [img ? w->img_list : w->connect_list addObject:o];
    return 0;
}

int32_t zx_wv_allow_connect(zx_wv *w, const uint8_t *origin, int64_t len) {
    on_main("zx_wv_allow_connect");
    return allow_host(w, origin, len, false);
}

int32_t zx_wv_allow_img(zx_wv *w, const uint8_t *origin, int64_t len) {
    on_main("zx_wv_allow_img");
    return allow_host(w, origin, len, true);
}

int32_t zx_wv_allow_open(zx_wv *cw, const uint8_t *url, int64_t len) {
    on_main("zx_wv_allow_open");
    ZxWindow *w = of_c(cw);
    if (w->ran) {
        return -3;
    }
    NSURLComponents *c = https_address(text_of(url, len, 2048), true);
    if (c == nil) {
        return -1;
    }
    [w->open_list addObject:c];
    return 0;
}

int32_t zx_wv_open_allowed(zx_wv *cw, const char *url) {
    ZxWindow *w = of_c(cw);
    if (url == NULL) {
        return 0;
    }
    NSURLComponents *c = [NSURLComponents componentsWithString:[NSString stringWithUTF8String:url]];
    if (c == nil || c.scheme == nil || [c.scheme caseInsensitiveCompare:@"https"] != NSOrderedSame ||
        c.user != nil || c.password != nil || c.percentEncodedHost.length == 0) {
        return 0;
    }
    NSString *path = c.percentEncodedPath;
    /* A path the server could read as another one is never opened: an escaped
     * `/`, `\` or `.`, a `\`, or a segment `.` or `..`. */
    NSString *low = path.lowercaseString;
    if ([low containsString:@"%2f"] || [low containsString:@"%5c"] || [low containsString:@"%2e"] ||
        [path containsString:@"\\"] || [[path componentsSeparatedByString:@"/"] containsObject:@".."] ||
        [[path componentsSeparatedByString:@"/"] containsObject:@"."]) {
        return 0;
    }
    for (NSURLComponents *a in w->open_list) {
        if ([a.percentEncodedHost caseInsensitiveCompare:c.percentEncodedHost] != NSOrderedSame ||
            port_of(a) != port_of(c)) {
            continue;
        }
        NSString *p = a.percentEncodedPath;
        if (p.length == 0 || [p isEqualToString:@"/"]) {
            return 1;
        }
        if ([path hasPrefix:p] &&
            (path.length == p.length || [p hasSuffix:@"/"] || [path characterAtIndex:p.length] == '/')) {
            return 1;
        }
    }
    return 0;
}

int32_t zx_wv_load(zx_wv *cw, const uint8_t *path, int64_t len) {
    on_main("zx_wv_load");
    ZxWindow *w = of_c(cw);
    NSString *p = text_of(path, len, 1023);
    /* A NUL would end the name `find_asset` sees, not the address. */
    if (p == nil || (len > 0 && memchr(path, 0, (size_t)len) != NULL) || find_asset(w, p.UTF8String) == NULL) {
        return -1;
    }
    w->start = p;
    if (w->running) {
        NSURL *u = [NSURL URLWithString:[NSString stringWithFormat:@"%@://%@/%@", SCHEME, HOST, p]];
        [w->view loadRequest:[NSURLRequest requestWithURL:u]];
    }
    return 0;
}

void zx_wv_set_opener(zx_wv *cw, zx_wv_opener f, void *cx) {
    on_main("zx_wv_set_opener");
    ZxWindow *w = of_c(cw);
    w->opener = f;
    w->opener_cx = cx;
}

/* A regular expression that matches exactly the text `s`, whose characters
 * are those `https_address` lets through. */
static NSString *literal(NSString *s) {
    return [s stringByReplacingOccurrencesOfString:@"." withString:@"\\."];
}

/* The rules of the content blocker: every load is blocked but those of the
 * app's own pages, and the top documents of the addresses that may be opened
 * outside (they reach the policy of navigation, which opens them and loads
 * nothing). WebKit applies them before the network is touched; without them
 * a click on a link connects to its server before the policy is asked. Built
 * as values, not as text. */
static NSString *rules(ZxWindow *w) {
    NSMutableArray *r = [NSMutableArray new];
    [r addObject:@{@"trigger" : @{@"url-filter" : @".*"}, @"action" : @{@"type" : @"block"}}];
    [r addObject:@{
        @"trigger" : @{@"url-filter" : @"^zex-app://app/"},
        @"action" : @{@"type" : @"ignore-previous-rules"}
    }];
    /* The hosts of `connect-src` and `img-src`: `raw` is fetch, XMLHttpRequest
     * and WebSocket. */
    for (int img = 0; img < 2; img++) {
        for (NSString *o in img ? w->img_list : w->connect_list) {
            NSURLComponents *c = [NSURLComponents componentsWithString:o];
            NSString *host = literal(c.percentEncodedHost);
            NSString *port = c.port != nil ? [NSString stringWithFormat:@":%@", c.port] : @"(:443)?";
            for (NSString *scheme in img ? @[ @"https" ] : @[ @"https", @"wss" ]) {
                NSString *f = [NSString stringWithFormat:@"^%@://%@%@/", scheme, host, port];
                [r addObject:@{
                    @"trigger" : @{@"url-filter" : f, @"resource-type" : @[ img ? @"image" : @"raw" ]},
                    @"action" : @{@"type" : @"ignore-previous-rules"}
                }];
            }
        }
    }
    for (NSURLComponents *c in w->open_list) {
        NSString *port = c.port != nil ? [NSString stringWithFormat:@":%@", c.port] : @"(:443)?";
        NSString *path = c.percentEncodedPath.length > 0 ? literal(c.percentEncodedPath) : @"/";
        NSString *f = [NSString stringWithFormat:@"^https://%@%@%@", literal(c.percentEncodedHost.lowercaseString), port, path];
        [r addObject:@{
            @"trigger" : @{@"url-filter" : f, @"resource-type" : @[ @"document" ], @"load-context" : @[ @"top-frame" ]},
            @"action" : @{@"type" : @"ignore-previous-rules"}
        }];
    }
    NSData *d = [NSJSONSerialization dataWithJSONObject:r options:0 error:nil];
    return [[NSString alloc] initWithData:d encoding:NSUTF8StringEncoding];
}

/* Where the network of the webview goes: a socket of this process that
 * listens and is never read. WebKit connects to the server of a link that is
 * clicked while it asks the policy of navigation, before any rule applies;
 * through this proxy that connection ends here, and neither the address nor
 * the name of the server leaves the machine. -1 when it cannot be made. */
static int open_sink(uint16_t *port) {
    int s = socket(AF_INET, SOCK_STREAM, 0);
    if (s < 0) {
        return -1;
    }
    struct sockaddr_in a;
    memset(&a, 0, sizeof a);
    a.sin_family = AF_INET;
    a.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    socklen_t n = sizeof a;
    if (bind(s, (struct sockaddr *)&a, sizeof a) != 0 || listen(s, 1) != 0 ||
        getsockname(s, (struct sockaddr *)&a, &n) != 0) {
        close(s);
        return -1;
    }
    *port = ntohs(a.sin_port);
    return s;
}

/* Every connection of the webview goes to the sink but those to the hosts
 * the program allowed for `connect-src` and `img-src`. */
static bool sink_network(ZxWindow *w, WKWebsiteDataStore *ds) {
    if (@available(macOS 14.0, *)) {
        uint16_t port = 0;
        w->sink = open_sink(&port);
        if (w->sink < 0) {
            return false;
        }
        char ps[8];
        snprintf(ps, sizeof ps, "%u", (unsigned)port);
        nw_endpoint_t ep = nw_endpoint_create_host("127.0.0.1", ps);
        nw_proxy_config_t pc = nw_proxy_config_create_http_connect(ep, NULL);
        for (NSString *o in [w->connect_list arrayByAddingObjectsFromArray:w->img_list]) {
            NSURLComponents *c = [NSURLComponents componentsWithString:o];
            nw_proxy_config_add_excluded_domain(pc, c.percentEncodedHost.UTF8String);
        }
        ds.proxyConfigurations = @[ pc ];
        return true;
    }
    /* Before macOS 14 there is no way to give the webview a proxy: a click
     * on a link connects to its server (no request is sent) before the
     * policy refuses it. docs/M6-PLAN.md says so. */
    return true;
}

/* WebRTC off: a preference that WebKit has on macOS 11 to 26 but does not
 * publish. When it is not found, NO_RTC_SCRIPT still takes the names away. */
static void no_rtc(WKPreferences *p) {
    SEL set = NSSelectorFromString(@"_setPeerConnectionEnabled:");
    if ([p respondsToSelector:set]) {
        ((void (*)(id, SEL, BOOL))objc_msgSend)(p, set, NO);
    }
}

static void make_view(ZxWindow *w) {
    WKWebViewConfiguration *c = [WKWebViewConfiguration new];
    c.websiteDataStore = [WKWebsiteDataStore nonPersistentDataStore];
    if (!sink_network(w, c.websiteDataStore)) {
        w->failed = true;
    }
    c.preferences.javaScriptCanOpenWindowsAutomatically = NO;
    no_rtc(c.preferences);
    w->handler = [ZxHandler new];
    w->handler.owner = w;
    [c setURLSchemeHandler:w->handler forURLScheme:SCHEME];
    WKUserContentController *uc = c.userContentController;
    [uc addScriptMessageHandlerWithReply:w->handler contentWorld:WKContentWorld.pageWorld name:@"zex"];
    WKUserScript *s = [[WKUserScript alloc] initWithSource:PAGE_SCRIPT
                                             injectionTime:WKUserScriptInjectionTimeAtDocumentStart
                                          forMainFrameOnly:YES
                                            inContentWorld:WKContentWorld.pageWorld];
    [uc addUserScript:s];
    [uc addUserScript:[[WKUserScript alloc] initWithSource:NO_RTC_SCRIPT
                                             injectionTime:WKUserScriptInjectionTimeAtDocumentStart
                                          forMainFrameOnly:NO
                                            inContentWorld:WKContentWorld.pageWorld]];
    w->csp = policy(w);
    NSRect r = NSMakeRect(0, 0, w->width, w->height);
    w->view = [[WKWebView alloc] initWithFrame:r configuration:c];
    w->view.navigationDelegate = w;
    w->view.UIDelegate = w;
    w->view.allowsBackForwardNavigationGestures = NO;
    if ((w->flags & ZX_WV_INSPECTABLE) != 0) {
        if (@available(macOS 13.3, *)) {
            w->view.inspectable = YES;
        }
    }
    NSWindowStyleMask m = NSWindowStyleMaskTitled | NSWindowStyleMaskClosable |
                          NSWindowStyleMaskMiniaturizable | NSWindowStyleMaskResizable;
    w->window = [[NSWindow alloc] initWithContentRect:r
                                            styleMask:m
                                              backing:NSBackingStoreBuffered
                                                defer:NO];
    w->window.releasedWhenClosed = NO;
    w->window.title = w->title;
    w->window.delegate = w;
    w->window.contentView = w->view;
    [w->window center];
}

int32_t zx_wv_run(zx_wv *cw, zx_wv_on_call on_call, void *cx) {
    on_main("zx_wv_run");
    ZxWindow *w = of_c(cw);
    if (w->ran || any_running || on_call == NULL || w->start == nil) {
        return -3;
    }
    w->ran = true;
    any_running = true;
    w->running = true;
    w->on_call = on_call;
    w->cx = cx;
    [NSApplication sharedApplication];
    bool hidden = (w->flags & ZX_WV_HIDDEN) != 0;
    [NSApp setActivationPolicy:hidden ? NSApplicationActivationPolicyProhibited
                                      : NSApplicationActivationPolicyRegular];
    id<NSApplicationDelegate> before = NSApp.delegate;
    NSApp.delegate = w;
    menu(w);
    make_view(w);
    if (w->failed) {
        fputs("zex: the network of the window could not be closed\n", stderr);
        w->running = false;
        any_running = false;
        NSApp.delegate = before;
        return -4;
    }
    /* The page is loaded once the blocker is in place; a store of its own
     * in a new temporary directory, which goes when the list is compiled. */
    NSURL *dir = [NSURL fileURLWithPath:[NSTemporaryDirectory()
                                            stringByAppendingPathComponent:[[NSUUID UUID] UUIDString]]
                            isDirectory:YES];
    WKContentRuleListStore *store = [WKContentRuleListStore storeWithURL:dir];
    NSString *start = w->start;
    [store compileContentRuleListForIdentifier:@"zex"
                        encodedContentRuleList:rules(w)
                             completionHandler:^(WKContentRuleList *list, NSError *e) {
                               [[NSFileManager defaultManager] removeItemAtURL:dir error:nil];
                               if (list == nil || !w->running) {
                                   fprintf(stderr, "zex: the content blocker could not be made: %s\n",
                                           e.localizedDescription.UTF8String);
                                   w->failed = true;
                                   stop_loop();
                                   return;
                               }
                               [w->view.configuration.userContentController addContentRuleList:list];
                               NSURL *u = [NSURL URLWithString:[NSString stringWithFormat:@"%@://%@/%@", SCHEME, HOST, start]];
                               [w->view loadRequest:[NSURLRequest requestWithURL:u]];
                             }];
    __weak ZxWindow *weak = w;
    w->monitor = [NSEvent
        addLocalMonitorForEventsMatchingMask:NSEventMaskLeftMouseUp | NSEventMaskKeyDown
                                     handler:^NSEvent *(NSEvent *e) {
                                       ZxWindow *s = weak;
                                       bool key = e.type == NSEventTypeKeyDown &&
                                                  (e.keyCode == 36 || e.keyCode == 76 || e.keyCode == 49);
                                       if (s != nil && e.window == s->window &&
                                           (e.type == NSEventTypeLeftMouseUp || key)) {
                                           s->gesture_at = e.timestamp;
                                           s->gesture = true;
                                       }
                                       return e;
                                     }];
    if (!hidden) {
        [w->window makeKeyAndOrderFront:nil];
        [NSApp activateIgnoringOtherApps:YES];
    }
    [NSApp run];
    w->running = false;
    any_running = false;
    refuse_pending(w, @"zex: the window was closed");
    [w->view stopLoading];
    w->view.navigationDelegate = nil;
    w->view.UIDelegate = nil;
    [w->view.configuration.userContentController removeAllScriptMessageHandlers];
    w->window.delegate = nil;
    [w->window orderOut:nil];
    [NSEvent removeMonitor:w->monitor];
    w->monitor = nil;
    /* The page ends with the run: no script of it goes on, nor its network. */
    w->window.contentView = nil;
    w->view = nil;
    if (w->sink >= 0) {
        close(w->sink);
        w->sink = -1;
    }
    NSApp.delegate = before;
    return w->failed ? -4 : w->stopped_by_program ? 1 : 0;
}

int32_t zx_wv_reply(zx_wv *cw, uint64_t call, int32_t ok, const uint8_t *text, int64_t len) {
    on_main("zx_wv_reply");
    ZxWindow *w = of_c(cw);
    NSNumber *k = @(call);
    void (^reply)(id, NSString *) = w->pending[k];
    if (reply == nil) {
        return -1;
    }
    NSString *t = text_of(text, len, ZX_WV_MAX_ARG);
    [w->pending removeObjectForKey:k];
    if (t == nil) {
        /* The call is settled all the same: a call left pending would hold
         * one of the 64 places for good. */
        reply(nil, @"zex: the reply is too long or not UTF-8");
        return -2;
    }
    if (ok) {
        reply(t, nil);
    } else {
        reply(nil, t.length > 0 ? t : @"zex: error");
    }
    return 0;
}

int32_t zx_wv_emit(zx_wv *cw, const uint8_t *name, int64_t name_len, const uint8_t *data,
                   int64_t data_len) {
    on_main("zx_wv_emit");
    ZxWindow *w = of_c(cw);
    NSString *n = text_of(name, name_len, 64);
    if (n == nil || !command_name(n)) {
        return -1;
    }
    NSString *d = text_of(data, data_len, ZX_WV_MAX_ARG);
    if (d == nil) {
        return -2;
    }
    if (!w->running || w->view == nil) {
        return -3;
    }
    [w->view callAsyncJavaScript:EMIT_SCRIPT
                       arguments:@{@"e" : n, @"d" : d}
                         inFrame:nil
                  inContentWorld:WKContentWorld.pageWorld
               completionHandler:nil];
    return 0;
}

int32_t zx_wv_sink_count(zx_wv *cw) {
    on_main("zx_wv_sink_count");
    ZxWindow *w = of_c(cw);
    if (w->sink < 0) {
        return -1;
    }
    int32_t n = 0;
    for (;;) {
        fd_set r;
        FD_ZERO(&r);
        FD_SET(w->sink, &r);
        struct timeval none = {0, 0};
        if (select(w->sink + 1, &r, NULL, NULL, &none) != 1) {
            return n;
        }
        int c = accept(w->sink, NULL, NULL);
        if (c < 0) {
            return n;
        }
        close(c);
        n++;
    }
}

void zx_wv_quit(zx_wv *cw) {
    on_main("zx_wv_quit");
    ZxWindow *w = of_c(cw);
    if (w->running) {
        stop_loop();
    }
}

void zx_wv_free(zx_wv *cw) {
    on_main("zx_wv_free");
    if (cw == NULL) {
        return;
    }
    ZxWindow *w = (__bridge ZxWindow *)(void *)cw;
    if (w->running) {
        fputs("abort: a window is ended while it runs\n", stderr);
        abort();
    }
    ZxWindow *gone = (__bridge_transfer ZxWindow *)(void *)cw;
    [gone->window close];
    gone = nil;
}
