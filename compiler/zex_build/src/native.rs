//! Native code behind library modules. A module in `lib/` that needs system code
//! has its source in `runtime/`, and that's only added to programs that call one of
//! the module's C functions.
//!
//! The table lists only modules in `lib/`, and only C functions declared by `lib/`
//! count. A program that declares `zx_wv_new` itself gets nothing from here and
//! fails to link. If a program doesn't use the module, its build is the same as
//! with an empty table: same files, flags and link line.

use zex_zir::ir::Module;

/// What a library module brings along.
pub(crate) struct Native {
    /// Module name as written in `import`.
    pub module: &'static str,
    /// Common prefix of its C functions.
    pub prefix: &'static str,
    /// Prefix of the targets it supports (as in `macos-arm64`).
    pub os: &'static str,
    /// Name and text of the file to compile, and of the header it includes.
    pub source: (&'static str, &'static str),
    pub header: (&'static str, &'static str),
    /// Extra flags for compiling `source`, after the program's own.
    pub cflags: &'static [&'static str],
    /// Extra arguments for linking the program.
    pub link: &'static [&'static str],
    /// C file the build generates for each program, from `zex.toml`.
    pub app: &'static str,
}

pub(crate) const NATIVE: &[Native] = &[Native {
    module: "std.ui.webview",
    prefix: "zx_wv_",
    os: "macos",
    source: (
        "zex_wv_macos.m",
        include_str!("../../../runtime/zex_wv_macos.m"),
    ),
    header: ("zex_wv.h", include_str!("../../../runtime/zex_wv.h")),
    // Runs on macOS 11 and later, checked at compile time.
    cflags: &[
        "-fobjc-arc",
        "-mmacosx-version-min=11.0",
        "-Werror=unguarded-availability-new",
    ],
    link: &[
        "-framework",
        "Cocoa",
        "-framework",
        "WebKit",
        "-framework",
        "Network",
    ],
    app: "zex_wv_app.c",
}];

/// Entries of the table that the program calls into.
pub(crate) fn used(m: &Module) -> Vec<&'static Native> {
    NATIVE
        .iter()
        .filter(|n| {
            m.cfuncs.iter().any(|c| {
                c.lib
                    && c.body.is_none()
                    && c.link.as_deref().is_some_and(|l| l.starts_with(n.prefix))
            })
        })
        .collect()
}

/// Whether `n` can be built for the target; `None` means the host.
pub(crate) fn for_target(n: &Native, target: Option<&str>) -> bool {
    match target {
        Some(t) => t.starts_with(n.os),
        None => std::env::consts::OS == n.os,
    }
}
