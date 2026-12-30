//! Module loading, name resolution and type checking.

pub mod body;
pub mod call;
pub mod checker;
pub mod collect;
pub mod conds;
pub mod consteval;
pub mod expr;
pub mod ffi;
pub mod lend;
pub mod loader;
pub mod ops;
pub mod pattern;
pub mod program;
mod send;
pub mod sizes;
pub mod stmt;
pub mod tier;
pub mod types;
pub mod values;

pub use loader::{
    load_program, open_package, open_package_from, Disk, Failed, Files, Loaded, Mode, Package,
    Parsed, Sources,
};
pub use program::Program;

use zex_syntax::{limits, Diags, SourceMap};

/// Everything the checker worked out, even if the program has errors. This is for
/// the language server. Anything that depends on a broken piece of the program is
/// missing, so every table lookup can fail. The rest of the compiler only ever sees
/// the error-free `Program` from [`check`].
pub struct Tables {
    pub program: Program,
    /// Per module: (item index, what the import refers to).
    pub imports: Vec<Vec<(usize, Option<program::ModRef>)>>,
}

/// Whether the test-only switches are compiled in (feature `internal-switches`).
/// `zex --version` reports it.
pub const INTERNAL_SWITCHES: bool = cfg!(feature = "internal-switches");

fn passes(c: &mut checker::Checker, mode: Mode) {
    c.collect_defs();
    c.collect_imports();
    c.collect_generics();
    c.refined_bases();
    c.collect_ifaces();
    c.collect_types();
    c.run_deferred();
    c.collect_sigs();
    c.run_deferred();
    c.check_layouts();
    c.tier_types();
    c.check_links();
    c.check_exports();
    c.static_annotations();
    c.check_conformance();
    c.check_consts();
    c.error_types_are_send();
    c.check_statics();
    c.check_bodies();
    c.run_deferred();
    c.check_sizes();
    c.drop_runs_once();
    c.find_main();
    if mode == Mode::Test {
        c.collect_tests();
    }
}

/// Checks a loaded program. On errors, returns just the source map, which is needed
/// to render the diagnostics.
pub fn check(loaded: Loaded, mode: Mode) -> (Result<Program, SourceMap>, Diags) {
    let (t, diags) = check_tables(loaded, mode);
    let p = match t {
        Ok(t) if diags.has_errors() => Err(t.program.sm),
        t => t.map(|t| t.program),
    };
    (p, diags)
}

/// Drops warnings about dependencies of the package being built: whoever is
/// building it can't fix them. `theirs` comes from `Loaded`.
pub fn only_ours(diags: &mut Diags, theirs: &[bool]) {
    // Module index == file index.
    let of = |f: zex_syntax::span::FileId| theirs.get(f.0 as usize).is_some_and(|t| *t);
    diags.retain(|d| d.is_error() || !of(d.span.file));
}

/// Like [`check`], but returns the tables even if there are errors. `Err` means the
/// standard library is broken: its well-known types are missing.
pub fn check_tables(loaded: Loaded, mode: Mode) -> (Result<Tables, SourceMap>, Diags) {
    let Loaded {
        sm,
        modules,
        roots,
        imports,
        test_modules,
        c_char_unsigned,
        theirs,
        ..
    } = loaded;
    let new = || {
        let mut c =
            checker::Checker::new(&modules, &imports, &sm, roots.clone(), test_modules.clone());
        c.c_char_unsigned = c_char_unsigned;
        c.require_main = mode == Mode::Run;
        c
    };
    let mut c = new();
    let done = limits::within(limits::CHECK, sm.bytes(), || {
        loop {
            passes(&mut c, mode);
            // Whether a type parameter of a view type is ever a view is only known once
            // everything has been checked. If we learn of new ones, check it all again
            // with that knowledge.
            let views = c.params_with_views();
            if views.is_subset(&c.view_params) {
                break;
            }
            c = new();
            c.view_params = views;
        }
        #[cfg(feature = "internal-switches")]
        {
            let skipped = skipped_codes();
            c.diags.retain(|d| !skipped.contains(&d.code));
        }
        match c.diags.has_errors() {
            true => consteval::KnownConsts::default(),
            false => c.known_consts(sm.bytes()),
        }
    });
    let const_vals = match done {
        Ok(k) => k,
        Err(t) => {
            c.diags.push(t.diagnostic());
            consteval::KnownConsts::default()
        }
    };
    let wk = c.wk;
    let copy_tys: std::collections::HashSet<types::TyId> = if wk.is_some() && !c.diags.has_errors()
    {
        (0..c.types.len() as u32)
            .map(types::TyId)
            .filter(|&t| c.is_copy(t))
            .collect()
    } else {
        Default::default()
    };
    let checker::Checker {
        mut diags,
        defs,
        types,
        type_info,
        iface_info,
        iface_args,
        fn_sigs,
        expr_ty,
        res,
        calls,
        pat_variant,
        pat_some,
        pat_ty,
        where_is_range,
        refine_checks,
        captures,
        once,
        lent_to_group,
        side_by_side,
        sent,
        group_fails,
        groups,
        const_tys,
        local_tys,
        error_ty,
        main,
        tests,
        recv_modes,
        raw_tys,
        lend,
        view_params,
        ..
    } = c;
    only_ours(&mut diags, &theirs);
    let wk = match wk {
        Some(wk) => wk,
        None => return (Err(sm), diags),
    };
    let program = Program {
        sm,
        modules,
        defs,
        types,
        type_info,
        iface_info,
        iface_args,
        fn_sigs,
        expr_ty,
        res,
        calls,
        pat_variant,
        pat_some,
        pat_ty,
        where_is_range,
        refine_checks,
        captures,
        once,
        lent_to_group,
        side_by_side,
        sent,
        group_fails,
        groups,
        const_tys,
        const_vals,
        local_tys,
        wk,
        error_ty,
        main,
        tests,
        copy_tys,
        recv_modes,
        raw_tys,
        lend,
        view_params,
        root_module: roots.first().copied().unwrap_or(usize::MAX),
    };
    (Ok(Tables { program, imports }), diags)
}

#[cfg(feature = "internal-switches")]
thread_local! {
    static SKIP_EARLY_VIEWS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static SKIP_CLOSURES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static SKIP_SENDS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Test-only (feature `internal-switches`, which only the `zex_cli` tests
/// turn on; the shipped `zex` doesn't have it). Suppresses the early view
/// diagnostics E0726 and E0727 for whatever this thread checks from here
/// on, so that a test can see the check on concrete types in ZIR reject the
/// program by itself.
#[cfg(feature = "internal-switches")]
#[doc(hidden)]
pub fn skip_early_views(on: bool) {
    SKIP_EARLY_VIEWS.with(|c| c.set(on));
}

/// Test-only, like [`skip_early_views`]. Suppresses E0510 and E0703 for borrowing
/// closures passed to something that keeps them (`Checker::escape_check` and
/// `own_escape_check`), leaving it to ZIR to reject the program.
#[cfg(feature = "internal-switches")]
#[doc(hidden)]
pub fn skip_closure_escapes(on: bool) {
    SKIP_CLOSURES.with(|c| c.set(on));
}

/// Test-only, like [`skip_early_views`]. Suppresses the `Send` errors (spec §31.1),
/// leaving it to ZIR to reject the program (`zex_zir/src/send.rs`).
#[cfg(feature = "internal-switches")]
#[doc(hidden)]
pub fn skip_sends(on: bool) {
    SKIP_SENDS.with(|c| c.set(on));
}

#[cfg(feature = "internal-switches")]
fn skipped_codes() -> Vec<&'static str> {
    let mut codes = Vec::new();
    if SKIP_EARLY_VIEWS.with(|c| c.get()) {
        codes.extend(["E0726", "E0727"]);
    }
    if SKIP_CLOSURES.with(|c| c.get()) {
        codes.extend(["E0510", "E0703"]);
    }
    if SKIP_SENDS.with(|c| c.get()) {
        codes.extend(["E0417", "E0436", "E0850", "E0854"]);
    }
    codes
}
