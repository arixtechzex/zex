/* Time zones by name on Windows, which has no /usr/share/zoneinfo. The ICU library that
 * comes with Windows 10 1903 and later (icu.dll) knows the zones of the IANA database.
 * `zx_zone_tzif` asks it for the changes of a zone and writes them as a TZif file (RFC 9636),
 * so that `lib/std/time_calendar.zex` reads them with the same checks as a file.
 *
 * ICU gives each change separately and has no form for the rule that continues forever. The
 * footer of the file is worked out here from the changes of 2038 to 2099, and only written if
 * it gives every one of them.
 *
 * ICU doesn't give the short names of the database (`CEST`, `+07`) either. They come from its
 * long English names, by the table `KNOWN`, and are the offset where that has none.
 *
 * Windows brings its own edition of the database and may be years behind: Windows 11 25H2 has
 * 2022g, which knows nothing of the summer time that Egypt has again since 2023. */
#ifdef _WIN32

#include "zex_rt.h"

#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#include <windows.h>

#include <math.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

/* What of ICU's C interface is used here (unicode/ucal.h). Not every MinGW has the header. */
typedef void ucal;
typedef struct icu {
    ucal *(*open_zone)(const uint16_t *zone, int32_t len, const char *locale, int type, int *e);
    void (*close_zone)(ucal *c);
    void (*set_millis)(ucal *c, double ms, int *e);
    int32_t (*get)(const ucal *c, int field, int *e);
    int8_t (*next_change)(const ucal *c, int which, double *ms, int *e);
    int32_t (*canonical)(const uint16_t *zone, int32_t len, uint16_t *to, int32_t room,
                         int8_t *known, int *e);
    int32_t (*long_name)(const ucal *c, int which, const char *locale, uint16_t *to, int32_t room,
                         int *e);
} icu;
/* UCAL_GREGORIAN; UCAL_ZONE_OFFSET and UCAL_DST_OFFSET; UCAL_TZ_TRANSITION_NEXT; UCAL_STANDARD
 * and UCAL_DST. */
enum { GREGORIAN = 1, ZONE_OFFSET = 15, DST_OFFSET = 16, NEXT = 0, STANDARD = 0, SUMMER = 2 };
/* Always named: ICU only asks the system for the user's language if it has none. */
#define LOCALE "en_US"

typedef void (*any)(void);

static any find(HMODULE m, const char *name) { return (any)(void *)GetProcAddress(m, name); }

/* False: there is no such library here, or it is too old. */
static bool load_icu(icu *u) {
    static HMODULE found;
    HMODULE m = __atomic_load_n(&found, __ATOMIC_ACQUIRE);
    if (m == NULL) {
        /* Only from the system's own directory. It is never unloaded, so two threads may do this. */
        m = LoadLibraryExW(L"icu.dll", NULL, LOAD_LIBRARY_SEARCH_SYSTEM32);
        if (m == NULL) {
            return false;
        }
        __atomic_store_n(&found, m, __ATOMIC_RELEASE);
    }
#define FIND(field, name) (u->field = (__typeof__(u->field))find(m, name)) != NULL
    return FIND(open_zone, "ucal_open") && FIND(close_zone, "ucal_close") &&
           FIND(set_millis, "ucal_setMillis") && FIND(get, "ucal_get") &&
           FIND(next_change, "ucal_getTimeZoneTransitionDate") &&
           FIND(canonical, "ucal_getCanonicalTimeZoneID") &&
           FIND(long_name, "ucal_getTimeZoneDisplayName");
#undef FIND
}

/* ------------------------------------------------------------- names */

/* ICU's long names, and what the database writes for them. */
static const char *const KNOWN[][2] = {
    {"Alaska Daylight Time", "AKDT"},
    {"Alaska Standard Time", "AKST"},
    {"American Samoa Standard Time", "SST"},
    {"Atlantic Daylight Time", "ADT"},
    {"Atlantic Standard Time", "AST"},
    {"Australian Central Daylight Time", "ACDT"},
    {"Australian Central Standard Time", "ACST"},
    {"Australian Eastern Daylight Time", "AEDT"},
    {"Australian Eastern Standard Time", "AEST"},
    {"Australian Western Standard Time", "AWST"},
    {"British Summer Time", "BST"},
    {"Central Africa Time", "CAT"},
    {"Central Daylight Time", "CDT"},
    {"Central European Standard Time", "CET"},
    {"Central European Summer Time", "CEST"},
    {"Central Indonesia Time", "WITA"},
    {"Central Standard Time", "CST"},
    {"Chamorro Standard Time", "ChST"},
    {"China Standard Time", "CST"},
    {"Coordinated Universal Time", "UTC"},
    {"Cuba Daylight Time", "CDT"},
    {"Cuba Standard Time", "CST"},
    {"East Africa Time", "EAT"},
    {"Eastern Daylight Time", "EDT"},
    {"Eastern European Standard Time", "EET"},
    {"Eastern European Summer Time", "EEST"},
    {"Eastern Indonesia Time", "WIT"},
    {"Eastern Standard Time", "EST"},
    {"Greenwich Mean Time", "GMT"},
    {"Hawaii-Aleutian Daylight Time", "HDT"},
    {"Hawaii-Aleutian Standard Time", "HST"},
    {"Hong Kong Standard Time", "HKT"},
    {"India Standard Time", "IST"},
    {"Irish Standard Time", "IST"},
    {"Israel Daylight Time", "IDT"},
    {"Israel Standard Time", "IST"},
    {"Japan Standard Time", "JST"},
    {"Korean Standard Time", "KST"},
    {"Mexican Pacific Daylight Time", "MDT"},
    {"Mexican Pacific Standard Time", "MST"},
    {"Moscow Standard Time", "MSK"},
    {"Mountain Daylight Time", "MDT"},
    {"Mountain Standard Time", "MST"},
    {"New Zealand Daylight Time", "NZDT"},
    {"New Zealand Standard Time", "NZST"},
    {"Newfoundland Daylight Time", "NDT"},
    {"Newfoundland Standard Time", "NST"},
    {"Pacific Daylight Time", "PDT"},
    {"Pacific Standard Time", "PST"},
    {"Pakistan Standard Time", "PKT"},
    {"Philippine Standard Time", "PST"},
    {"Samoa Standard Time", "SST"},
    {"South Africa Standard Time", "SAST"},
    {"Taipei Standard Time", "CST"},
    {"Taiwan Standard Time", "CST"},
    {"West Africa Standard Time", "WAT"},
    {"West Africa Time", "WAT"},
    {"Western European Standard Time", "WET"},
    {"Western European Summer Time", "WEST"},
    {"Western Indonesia Time", "WIB"},
    {"Yukon Time", "MST"},
};

/* Zones that ICU has no names for, or names that say less than those of the database. */
static const char *const OWN[][3] = {
    {"America/Montreal", "EST", "EDT"},
    {"America/Santa_Isabel", "PST", "PDT"},
    {"Asia/Famagusta", "EET", "EEST"},
    {"CET", "CET", "CEST"},
    {"EET", "EET", "EEST"},
    {"EST", "EST", ""},
    {"Europe/Guernsey", "GMT", "BST"},
    {"Europe/Isle_of_Man", "GMT", "BST"},
    {"Europe/Jersey", "GMT", "BST"},
    {"Europe/Kirov", "MSK", "MSD"},
    {"Europe/Volgograd", "MSK", "MSD"},
    {"HST", "HST", ""},
    {"MET", "MET", "MEST"},
    {"MST", "MST", ""},
    {"WET", "WET", "WEST"},
};

/* Names that ICU knows and the database doesn't. Some mean another zone than one expects:
 * `IST` is India, `BST` is Bangladesh. They are as unknown here as on other systems. */
static const char NOT_IANA[] =
    " ACT AET AGT ART AST BET BST CAT CNT CST CTT EAT ECT IET IST JST MIT NET NST PLT PNT PRT PST"
    " SST VST Etc/Unknown ";

/* `name` has less than 256 characters and no space (`check_zone_name`). */
static bool refused(const char *name) {
    char spaced[260];
    snprintf(spaced, sizeof spaced, " %s ", name);
    return strncmp(name, "SystemV/", 8) == 0 || strstr(NOT_IANA, spaced) != NULL;
}

/* ------------------------------------------------------------- the zone */

#define DAY 86400
/* 0001-01-01, 2038-01-01, 2039-01-01 and 2100-01-01 in seconds since 1970. */
#define FIRST INT64_C(-62135596800)
#define Y2038 INT64_C(2145916800)
#define Y2039 INT64_C(2177452800)
#define Y2100 INT64_C(4102444800)

#define MOST_CHANGES 1024
#define MOST_KINDS 64
#define NAME_ROOM 16

typedef struct kind {
    int32_t offset;
    bool dst;
    char name[NAME_ROOM];
} kind;

typedef struct zone {
    const icu *u;
    ucal *c;
    /* The offset without summer time today, and today's names for it and for one hour of
     * summer time; "": the database has none. */
    int32_t now;
    char std[NAME_ROOM], dst[NAME_ROOM];
    kind kinds[MOST_KINDS];
    int kinds_n;
    int64_t at[MOST_CHANGES];
    uint8_t to[MOST_CHANGES];
    int n;
} zone;

static void short_name(zone *z, int which, char *to) {
    uint16_t w[128];
    char s[128];
    int e = 0;
    to[0] = '\0';
    int32_t n = z->u->long_name(z->c, which, LOCALE, w, 128, &e);
    if (e > 0 || n <= 0 || n >= 128) {
        return;
    }
    for (int32_t i = 0; i <= n; i += 1) {
        s[i] = i == n ? '\0' : w[i] < 128 ? (char)w[i] : '?';
    }
    for (size_t i = 0; i < sizeof KNOWN / sizeof *KNOWN; i += 1) {
        if (strcmp(s, KNOWN[i][0]) == 0) {
            snprintf(to, NAME_ROOM, "%s", KNOWN[i][1]);
        }
    }
}

/* The names of the time without and with summer time. `name` is the zone's. */
static void today_names(zone *z, const char *name) {
    char spaced[260];
    snprintf(spaced, sizeof spaced, " %s ", name);
    /* Their local time is that of a country where the database has a name for it, but the
     * database has none for them. */
    if (strstr(" Africa/Casablanca Africa/El_Aaiun Antarctica/Casey Antarctica/Troll Asia/Colombo"
               " Europe/Minsk Pacific/Apia ",
               spaced) != NULL) {
        return;
    }
    for (size_t i = 0; i < sizeof OWN / sizeof *OWN; i += 1) {
        if (strcmp(name, OWN[i][0]) == 0) {
            snprintf(z->std, NAME_ROOM, "%s", OWN[i][1]);
            snprintf(z->dst, NAME_ROOM, "%s", OWN[i][2]);
            return;
        }
    }
    if (strlen(name) == 7 && name[3] >= '5' && name[3] <= '8') {
        /* `EST5EDT` and three like it. */
        memcpy(z->std, name, 3);
        memcpy(z->dst, name + 4, 3);
        return;
    }
    short_name(z, STANDARD, z->std);
    short_name(z, SUMMER, z->dst);
    if (z->now == 0 && z->std[0] == '\0' && z->dst[0] != '\0') {
        /* London and Dublin: ICU has a name for their summer time only. */
        memcpy(z->std, "GMT", 4);
    }
}

/* `+07`, `-0330`, `+065640`: as the database writes an offset without a name. */
static void offset_name(int32_t offset, char *to) {
    int a = offset < 0 ? -offset : offset;
    int k = snprintf(to, NAME_ROOM, "%c%02d", offset < 0 ? '-' : '+', a / 3600);
    if (a % 3600 != 0) {
        k += snprintf(to + k, (size_t)(NAME_ROOM - k), "%02d", a / 60 % 60);
    }
    if (a % 60 != 0) {
        snprintf(to + k, (size_t)(NAME_ROOM - k), "%02d", a % 60);
    }
}

/* Seconds east of UTC at `ms`, and how many of them are summer time. */
static bool offsets(zone *z, double ms, int32_t *base, int32_t *summer) {
    int e = 0;
    z->u->set_millis(z->c, ms, &e);
    *base = z->u->get(z->c, ZONE_OFFSET, &e) / 1000;
    *summer = z->u->get(z->c, DST_OFFSET, &e) / 1000;
    int64_t all = (int64_t)*base + *summer;
    return e <= 0 && all > -DAY && all < DAY;
}

/* The number of the kind at `ms`, a new one if there is none like it; -1: it failed. */
static int kind_at(zone *z, double ms) {
    int32_t base, summer;
    if (!offsets(z, ms, &base, &summer)) {
        return -1;
    }
    kind k = {.offset = base + summer, .dst = summer != 0};
    const char *name = base != z->now ? "" : summer == 0 ? z->std : summer == 3600 ? z->dst : "";
    if (name[0] != '\0') {
        memcpy(k.name, name, NAME_ROOM);
    } else {
        offset_name(k.offset, k.name);
    }
    for (int i = 0; i < z->kinds_n; i += 1) {
        const kind *o = &z->kinds[i];
        if (o->offset == k.offset && o->dst == k.dst && strcmp(o->name, k.name) == 0) {
            return i;
        }
    }
    if (z->kinds_n == MOST_KINDS) {
        return -1;
    }
    z->kinds[z->kinds_n] = k;
    return z->kinds_n++;
}

/* All changes from year 1 to 2099. */
static bool read_changes(zone *z) {
    double ms = (double)FIRST * 1000;
    int last = kind_at(z, ms);
    if (last < 0) {
        return false;
    }
    for (;;) {
        /* The calendar is at `ms`: `kind_at` put it there. */
        double next;
        int e = 0;
        if (!z->u->next_change(z->c, NEXT, &next, &e) || e > 0) {
            return e <= 0;
        }
        if (!(next > ms)) {
            return false;
        }
        ms = next;
        int64_t at = (int64_t)floor(ms / 1000);
        if (at >= Y2100) {
            return true;
        }
        int k = kind_at(z, ms);
        if (k < 0) {
            return false;
        }
        /* ICU also reports a change that only it can tell from the time before. */
        if (k == last) {
            continue;
        }
        last = k;
        if (z->n == MOST_CHANGES || (z->n > 0 && at <= z->at[z->n - 1])) {
            return false;
        }
        z->at[z->n] = at;
        z->to[z->n] = (uint8_t)k;
        z->n += 1;
    }
}

/* ------------------------------------------------------------- the rule */

typedef struct date {
    int64_t y;
    int m, d;
} date;

/* The date `day` days after 1970-01-01, for years after 1970. */
static date date_of(int64_t day) {
    /* Counted from 0000-03-01, in which every leap day is the last of its year. */
    int64_t z = day + 719468, era = z / 146097, doe = z % 146097;
    int64_t yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    int64_t doy = doe - (365 * yoe + yoe / 4 - yoe / 100), mp = (5 * doy + 2) / 153;
    int m = (int)(mp < 10 ? mp + 3 : mp - 9);
    return (date){yoe + era * 400 + (m <= 2), m, (int)(doy - (153 * mp + 2) / 5 + 1)};
}

static int month_days(int64_t y, int m) {
    static const int days[] = {31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31};
    return days[m - 1] + (m == 2 && y % 4 == 0 && (y % 100 != 0 || y % 400 == 0));
}

/* What the changes to one of the two kinds have in common: `Mm.w.d/time`. */
typedef struct when {
    int month, week, weekday;
    int32_t time;
} when;

/* `at`: the `n` changes, in local time before each. The day of the rule may be some days before
 * or after that of the change, with a time under 0 or over 24 hours: a Friday before the last
 * Sunday is not the same week of each month, but the Thursday before it is. */
static bool same_day(const int64_t *at, int n, when *w) {
    static const int moves[] = {0, 1, -1, 2, -2, 3, -3, 4, -4, 5, -5, 6, -6};
    for (size_t k = 0; k < sizeof moves / sizeof *moves; k += 1) {
        int32_t time = (int32_t)(at[0] % DAY) + moves[k] * DAY;
        bool weeks[6] = {false, true, true, true, true, true};
        int month = 0, weekday = 0;
        bool ok = time >= -167 * 3600 && time <= 167 * 3600;
        for (int i = 0; i < n && ok; i += 1) {
            int64_t day = at[i] / DAY - moves[k];
            date d = date_of(day);
            int wd = (int)((day + 4) % 7);
            if (i == 0) {
                month = d.m;
                weekday = wd;
            }
            ok = d.m == month && wd == weekday && at[i] % DAY == at[0] % DAY;
            for (int j = 1; j < 5; j += 1) {
                weeks[j] = weeks[j] && (d.d - 1) / 7 == j - 1;
            }
            weeks[5] = weeks[5] && d.d + 7 > month_days(d.y, d.m);
        }
        for (int j = 1; j < 6 && ok; j += 1) {
            if (weeks[j]) {
                *w = (when){month, j, weekday, time};
                return true;
            }
        }
    }
    return false;
}

/* `-7`, `3:30`, `4:56:02`: an offset or a time in a rule. */
static void put_time(char *to, size_t room, int32_t s) {
    int a = s < 0 ? -s : s;
    int k = snprintf(to, room, "%s%d", s < 0 ? "-" : "", a / 3600);
    if (a % 3600 != 0) {
        k += snprintf(to + k, room - (size_t)k, ":%02d", a / 60 % 60);
    }
    if (a % 60 != 0) {
        snprintf(to + k, room - (size_t)k, ":%02d", a % 60);
    }
}

#define RULE_ROOM 160
#define RULE_YEARS 62

/* Writes the rule for the time after the last change, and drops the changes it gives from 2039
 * on. "": there is none, and the last change stays for good. */
static void make_rule(zone *z, char *to) {
    int from = z->n;
    while (from > 0 && z->at[from - 1] >= Y2038) {
        from -= 1;
    }
    const kind *std = &z->kinds[z->n > 0 ? z->to[z->n - 1] : 0], *dst = NULL;
    int64_t at[2][RULE_YEARS];
    char off[2][16], time[2][16];
    to[0] = '\0';
    if (from == z->n) {
        /* A rule can't say that it is always summer. */
        if (!std->dst) {
            put_time(off[0], sizeof off[0], -std->offset);
            snprintf(to, RULE_ROOM, "<%s>%s", std->name, off[0]);
        }
        return;
    }
    if (z->n - from != 2 * RULE_YEARS) {
        return;
    }
    for (int i = from; i < z->n; i += 1) {
        const kind *k = &z->kinds[z->to[i]], *was = &z->kinds[i > 0 ? z->to[i - 1] : 0];
        int year = (i - from) / 2;
        if (i < from + 2) {
            *(k->dst ? &dst : &std) = k;
        }
        int64_t local = z->at[i] + was->offset;
        if (k != (k->dst ? dst : std) || k->dst == was->dst ||
            date_of(local / DAY).y != 2038 + year) {
            return;
        }
        at[k->dst][year] = local;
    }
    when w[2];
    if (!same_day(at[0], RULE_YEARS, &w[0]) || !same_day(at[1], RULE_YEARS, &w[1])) {
        return;
    }
    put_time(off[0], sizeof off[0], -std->offset);
    put_time(off[1], sizeof off[1], -dst->offset);
    put_time(time[0], sizeof time[0], w[0].time);
    put_time(time[1], sizeof time[1], w[1].time);
    snprintf(to, RULE_ROOM, "<%s>%s<%s>%s,M%d.%d.%d/%s,M%d.%d.%d/%s", std->name, off[0], dst->name,
             off[1], w[1].month, w[1].week, w[1].weekday, time[1], w[0].month, w[0].week,
             w[0].weekday, time[0]);
    while (z->n > 0 && z->at[z->n - 1] >= Y2039) {
        z->n -= 1;
    }
}

/* ------------------------------------------------------------- the file */

typedef struct out {
    uint8_t *to;
    size_t n, room;
} out;

/* Counts on past the end; whoever is done compares `n` with `room`. */
static void put(out *o, const void *from, size_t n) {
    if (o->n <= o->room && n <= o->room - o->n) {
        memcpy(o->to + o->n, from, n);
    }
    o->n += n;
}

/* The lowest `n` bytes of `x`, the highest first. */
static void put_number(out *o, int64_t x, int n) {
    for (int i = n - 1; i >= 0; i -= 1) {
        uint8_t b = (uint8_t)((uint64_t)x >> (8 * i));
        put(o, &b, 1);
    }
}

static void put_header(out *o, int changes, int kinds, int chars) {
    static const uint8_t head[20] = "TZif2";
    put(o, head, sizeof head);
    /* UT indicators, standard indicators, leap seconds: none. */
    for (int i = 0; i < 3; i += 1) {
        put_number(o, 0, 4);
    }
    put_number(o, changes, 4);
    put_number(o, kinds, 4);
    put_number(o, chars, 4);
}

/* False: the names take more than the 256 bytes that the file can point into. */
static bool put_file(out *o, const zone *z, const char *rule) {
    /* The part with 32-bit times, which nobody who knows version 2 reads: one kind, UTC. */
    put_header(o, 0, 1, 4);
    put_number(o, 0, 6);
    put(o, "UTC", 4);
    int chars = 0;
    for (int i = 0; i < z->kinds_n; i += 1) {
        chars += (int)strlen(z->kinds[i].name) + 1;
    }
    if (chars > 256) {
        return false;
    }
    put_header(o, z->n, z->kinds_n, chars);
    for (int i = 0; i < z->n; i += 1) {
        put_number(o, z->at[i], 8);
    }
    put(o, z->to, (size_t)z->n);
    int name = 0;
    for (int i = 0; i < z->kinds_n; i += 1) {
        put_number(o, z->kinds[i].offset, 4);
        put_number(o, z->kinds[i].dst, 1);
        put_number(o, name, 1);
        name += (int)strlen(z->kinds[i].name) + 1;
    }
    for (int i = 0; i < z->kinds_n; i += 1) {
        put(o, z->kinds[i].name, strlen(z->kinds[i].name) + 1);
    }
    put(o, "\n", 1);
    put(o, rule, strlen(rule));
    put(o, "\n", 1);
    return true;
}

/* Not error numbers of the system: `zone_of_icu` in the library knows them. */
enum { NO_ZONE = -1, NO_ICU = -2, FAILED = -3 };

typedef struct ask {
    const char *name;
    uint8_t *to;
    size_t room;
    ptrdiff_t r;
} ask;

static ptrdiff_t zone_file(const char *name, out *o) {
    icu u;
    if (!load_icu(&u)) {
        return NO_ICU;
    }
    size_t n = strlen(name);
    uint16_t id[256], real[256];
    if (n == 0 || n >= 256 || refused(name)) {
        return NO_ZONE;
    }
    for (size_t i = 0; i < n; i += 1) {
        id[i] = (uint8_t)name[i];
    }
    /* `ucal_open` takes any name and gives UTC for one it doesn't know. `known` is false for
     * names such as `GMT+3`, which ICU understands but the database doesn't have. */
    int e = 0;
    int8_t known = 0;
    u.canonical(id, (int32_t)n, real, 256, &known, &e);
    if (e > 0 || !known) {
        return NO_ZONE;
    }
    /* Too big for a stack that somebody else made. */
    zone *z = calloc(1, sizeof *z);
    if (z == NULL) {
        return FAILED;
    }
    z->u = &u;
    z->c = u.open_zone(id, (int32_t)n, LOCALE, GREGORIAN, &e);
    ptrdiff_t r = FAILED;
    if (e <= 0 && z->c != NULL) {
        int32_t summer;
        FILETIME t;
        GetSystemTimeAsFileTime(&t);
        /* In 100 ns since 1601. */
        uint64_t since_1601 = (uint64_t)t.dwHighDateTime << 32 | t.dwLowDateTime;
        double ms = (double)(since_1601 / 10000) - 11644473600000.0;
        bool ok = offsets(z, ms, &z->now, &summer);
        today_names(z, name);
        if (ok && read_changes(z)) {
            char rule[RULE_ROOM];
            make_rule(z, rule);
            r = put_file(o, z, rule) && o->n <= o->room ? (ptrdiff_t)o->n : FAILED;
        }
    }
    if (z->c != NULL) {
        u.close_zone(z->c);
    }
    free(z);
    return r;
}

static void zone_now(void *arg) {
    ask *a = arg;
    out o = {a->to, 0, a->room};
    a->r = zone_file(a->name, &o);
}

/* Writes the TZif file of the zone `name` to `to`, which has `n` bytes (32 KiB are always
 * enough), and returns its length, or one of the numbers above. ICU reads files and needs more
 * stack than a task has. */
ptrdiff_t zx_zone_tzif(const int8_t *name, uint8_t *to, size_t n) {
    ask a = {(const char *)name, to, n, FAILED};
    zx_away(zone_now, &a);
    return a.r;
}

#else

/* ISO C wants something in every file. */
typedef int zx_no_zones_here;

#endif
