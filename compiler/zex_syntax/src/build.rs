//! The `build` module (spec §25.3): constants describing the build target,
//! evaluated during parsing for `@if(...)` and `const if`.
//!
//! The tree-walking interpreter always targets the host.

use crate::ast::*;
use crate::Span;

/// Which layers of the library a package may use (spec §27.1).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tier {
    Core,
    Alloc,
    #[default]
    Std,
}

impl Tier {
    pub fn name(self) -> &'static str {
        match self {
            Tier::Core => "core",
            Tier::Alloc => "alloc",
            Tier::Std => "std",
        }
    }
}

/// The build settings the parser needs.
#[derive(Clone, Copy, Debug, Default)]
pub struct BuildCfg {
    /// `build.test`: true under `zex test` (spec §36).
    pub test: bool,
    /// `build.mode == "release"`.
    pub release: bool,
    /// `build.os` and `build.arch`, if they differ from the host's.
    pub os: Option<&'static str>,
    pub arch: Option<&'static str>,
    pub tier: Tier,
    /// The package's features and whether each is enabled. `None` for a standalone
    /// file: it declares no features, so it may query any name.
    pub features: Option<&'static [(String, bool)]>,
    /// We're parsing the standard library, so `@lang` is allowed.
    pub lib: bool,
    /// `build.tasks`, only visible to `lib/`: the program may use tasks or threads.
    pub tasks: bool,
    /// The package has `unsafe = "deny"` (spec §22.1).
    pub deny_unsafe: bool,
    /// `zex check --strict`.
    pub strict: bool,
    /// Building for the interpreter, which has no raw memory.
    pub interp: bool,
}

#[derive(Clone, Debug, PartialEq)]
enum BVal {
    Str(String),
    Int(i128),
    Bool(bool),
}

impl BVal {
    fn kind(&self) -> &'static str {
        match self {
            BVal::Str(_) => "`str`",
            BVal::Int(_) => "an integer",
            BVal::Bool(_) => "`bool`",
        }
    }
}

const HELP: &str = "a condition uses the constants of `build` (`build.os`, `build.arch`, `build.target`, `build.mode`, `build.tier`, `build.endian`, `build.pointer_bits`, `build.test`, `build.feature(\"name\")`), literals, `== != < <= > >=`, `&&`, `||` and `!`";

/// The host OS, spelled as in `build.os`.
pub fn host_os() -> &'static str {
    match std::env::consts::OS {
        "macos" => "macos",
        "linux" => "linux",
        "windows" => "windows",
        "freebsd" => "freebsd",
        _ => "none",
    }
}

/// The host architecture, spelled as in `build.arch`.
pub fn host_arch() -> &'static str {
    std::env::consts::ARCH
}

/// The host target triple (`build.target`).
pub fn host_target() -> String {
    target_triple(host_os(), host_arch())
}

fn target_triple(os: &str, arch: &str) -> String {
    match os {
        "macos" => format!("{arch}-apple-darwin"),
        "linux" => format!("{arch}-unknown-linux-gnu"),
        "windows" => format!("{arch}-pc-windows-msvc"),
        "freebsd" => format!("{arch}-unknown-freebsd"),
        _ => format!("{arch}-unknown-none"),
    }
}

fn constant(name: &str, cfg: &BuildCfg) -> Option<BVal> {
    Some(match name {
        "os" => BVal::Str(cfg.os.unwrap_or_else(host_os).into()),
        "arch" => BVal::Str(cfg.arch.unwrap_or_else(host_arch).into()),
        "target" => BVal::Str(target_triple(
            cfg.os.unwrap_or_else(host_os),
            cfg.arch.unwrap_or_else(host_arch),
        )),
        "mode" => BVal::Str(if cfg.release { "release" } else { "debug" }.into()),
        "tier" => BVal::Str(cfg.tier.name().into()),
        "endian" => BVal::Str(
            if cfg!(target_endian = "little") {
                "little"
            } else {
                "big"
            }
            .into(),
        ),
        "pointer_bits" => BVal::Int(usize::BITS as i128),
        "test" => BVal::Bool(cfg.test),
        "tasks" if cfg.lib => BVal::Bool(cfg.tasks),
        _ => return None,
    })
}

/// Evaluates the condition of an `@if` or `const if`. On failure, returns the span
/// and message for an E0437 diagnostic.
pub fn eval_cond(e: &Expr, cfg: &BuildCfg) -> Result<bool, (Span, String, &'static str)> {
    match value(e, cfg)? {
        BVal::Bool(b) => Ok(b),
        v => Err((
            e.span,
            format!("a build condition must be a `bool`, found {}", v.kind()),
            HELP,
        )),
    }
}

fn is_build(e: &Expr) -> bool {
    matches!(&e.kind, ExprKind::Name(id) if id.name == "build")
}

fn value(e: &Expr, cfg: &BuildCfg) -> Result<BVal, (Span, String, &'static str)> {
    let bad = |e: &Expr| {
        Err((
            e.span,
            "this is not a constant expression on the `build` module".to_string(),
            HELP,
        ))
    };
    match &e.kind {
        ExprKind::Bool(b) => Ok(BVal::Bool(*b)),
        ExprKind::Int(v) => match i128::try_from(*v) {
            Ok(v) => Ok(BVal::Int(v)),
            Err(_) => bad(e),
        },
        ExprKind::Str(parts) => {
            let mut s = String::new();
            for p in parts {
                match p {
                    StrPart::Text(t) => s.push_str(t),
                    StrPart::Interp { .. } => return bad(e),
                }
            }
            Ok(BVal::Str(s))
        }
        ExprKind::Unary {
            op: UnOp::Not,
            expr,
        } => match value(expr, cfg)? {
            BVal::Bool(b) => Ok(BVal::Bool(!b)),
            v => Err((
                expr.span,
                format!("`!` needs a `bool`, found {}", v.kind()),
                HELP,
            )),
        },
        ExprKind::Binary { op, lhs, rhs } => {
            let a = value(lhs, cfg)?;
            let b = value(rhs, cfg)?;
            match op {
                BinOp::And | BinOp::Or => match (a, b) {
                    (BVal::Bool(x), BVal::Bool(y)) => {
                        Ok(BVal::Bool(if *op == BinOp::And { x && y } else { x || y }))
                    }
                    (x, y) => Err((
                        e.span,
                        format!(
                            "`{}` needs two `bool` values, found {} and {}",
                            op.as_str(),
                            x.kind(),
                            y.kind()
                        ),
                        HELP,
                    )),
                },
                BinOp::Eq | BinOp::Ne => {
                    if std::mem::discriminant(&a) != std::mem::discriminant(&b) {
                        return Err((
                            e.span,
                            format!("cannot compare {} with {}", a.kind(), b.kind()),
                            HELP,
                        ));
                    }
                    Ok(BVal::Bool((a == b) == (*op == BinOp::Eq)))
                }
                BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => match (a, b) {
                    (BVal::Int(x), BVal::Int(y)) => Ok(BVal::Bool(match op {
                        BinOp::Lt => x < y,
                        BinOp::Le => x <= y,
                        BinOp::Gt => x > y,
                        _ => x >= y,
                    })),
                    (x, y) => Err((
                        e.span,
                        format!(
                            "`{}` compares integers, found {} and {}",
                            op.as_str(),
                            x.kind(),
                            y.kind()
                        ),
                        HELP,
                    )),
                },
                _ => bad(e),
            }
        }
        ExprKind::Field { base, name } if is_build(base) => match constant(&name.name, cfg) {
            Some(v) => Ok(v),
            None => Err((
                name.span,
                format!("the `build` module has no constant `{}`", name.name),
                HELP,
            )),
        },
        ExprKind::Call { callee, args } => {
            let ExprKind::Field { base, name } = &callee.kind else {
                return bad(e);
            };
            if !is_build(base) || name.name != "feature" {
                return bad(e);
            }
            match args.as_slice() {
                [a] if a.name.is_none() && a.value.mode == UseMode::Plain => {
                    match value(&a.value.expr, cfg)? {
                        BVal::Str(s) => match cfg.features {
                            None => Ok(BVal::Bool(false)),
                            Some(fs) => match fs.iter().find(|f| f.0 == s) {
                                Some(f) => Ok(BVal::Bool(f.1)),
                                None => Err((
                                    a.span,
                                    format!("the package has no feature `{s}`"),
                                    "features are declared under `[features]` in `zex.toml`",
                                )),
                            },
                        },
                        v => Err((
                            a.span,
                            format!("`build.feature` takes a feature name, found {}", v.kind()),
                            HELP,
                        )),
                    }
                }
                _ => Err((
                    e.span,
                    "`build.feature` takes one feature name: `build.feature(\"name\")`".into(),
                    HELP,
                )),
            }
        }
        _ => bad(e),
    }
}
