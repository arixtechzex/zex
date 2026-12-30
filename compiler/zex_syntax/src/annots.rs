//! Every annotation the compiler knows, in one table: who may write it, where it
//! may appear, and what it does. The parser validates annotations against this
//! table. Code that acts on a `lib/`-only annotation must not rely on that
//! alone: it checks again that the declaration comes from the library, using the
//! flag set by the loader.

/// What an annotation is attached to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum On {
    /// A top-level Zex function.
    Fn,
    /// A method of a type.
    Method,
    /// A method of an interface.
    IfaceMethod,
    /// `extern "C" fn` with a body, callable from C.
    ExternBody,
    /// A C function, declared without a body.
    ExternFn,
    /// An `extern` block.
    ExternBlock,
    /// A C type declared in an `extern` block.
    CType,
    Type,
    Interface,
    Static,
    Const,
    Import,
    Test,
    /// A field of a record or variant.
    Field,
    Variant,
    Param,
    /// Anywhere else the parser accepts annotations.
    Other,
}

/// Who may write an annotation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Who {
    /// Any program.
    Anyone,
    /// Only the standard library in `lib/`. These are promises that we or the C
    /// compiler build on without checking, or hooks into the compiler itself.
    /// E0744 anywhere else.
    Lib,
}

/// One annotation.
#[derive(Debug)]
pub struct Row {
    pub name: &'static str,
    pub who: Who,
    /// Where it may appear. A known annotation in the wrong place is E0744, unless it
    /// has no effect yet (`now` is false).
    pub on: &'static [On],
    /// Whether this version acts on it. If not, using it is W0001 ("has no effect"),
    /// which is literally true: nothing reads it.
    pub now: bool,
    /// What it does, for the reference manual and `zex explain`.
    pub does: &'static str,
}

const ALL: &[On] = &[
    On::Fn,
    On::Method,
    On::IfaceMethod,
    On::ExternBody,
    On::ExternFn,
    On::ExternBlock,
    On::CType,
    On::Type,
    On::Interface,
    On::Static,
    On::Const,
    On::Import,
    On::Test,
    On::Field,
    On::Variant,
    On::Param,
    On::Other,
];
const FNS: &[On] = &[On::Fn, On::Method];
const HINT: &[On] = &[On::Fn, On::Method, On::ExternBody];

/// The table itself. Any annotation name the compiler looks for must be listed here.
pub const TABLE: &[Row] = &[
    Row {
        name: "if",
        who: Who::Anyone,
        on: ALL,
        now: true,
        does: "the declaration exists only when the condition holds for the build (§25.3); E0437 where it cannot stand",
    },
    Row {
        name: "repr",
        who: Who::Anyone,
        on: &[On::Type],
        now: true,
        does: "lays the type out as C does, or gives a choice its integer type (§25.1)",
    },
    Row {
        name: "packed",
        who: Who::Anyone,
        on: &[On::Type],
        now: true,
        does: "no padding between the fields (§25.1)",
    },
    Row {
        name: "align",
        who: Who::Anyone,
        on: &[On::Type, On::Static],
        now: true,
        does: "the alignment of the type or the static (§25.1)",
    },
    Row {
        name: "link",
        who: Who::Anyone,
        on: &[On::ExternBlock, On::ExternFn],
        now: true,
        does: "links the program with a library of C (§23)",
    },
    Row {
        name: "export",
        who: Who::Anyone,
        on: &[On::ExternBody],
        now: true,
        does: "C can call the function by this name (§23). It stands only before `extern \"C\"`, which is outside the safety claim. In `lib/`, the function is also in every program",
    },
    Row {
        name: "thread_local",
        who: Who::Anyone,
        on: &[On::Static],
        now: true,
        does: "one value for each thread (§25.2)",
    },
    Row {
        name: "skip",
        who: Who::Anyone,
        on: &[On::Test],
        now: true,
        does: "`zex test` does not run the test (§36)",
    },
    Row {
        name: "inline",
        who: Who::Anyone,
        on: HINT,
        now: true,
        does: "asks the C compiler to put the function into its callers",
    },
    Row {
        name: "noinline",
        who: Who::Anyone,
        on: HINT,
        now: true,
        does: "asks the C compiler not to put the function into its callers",
    },
    Row {
        name: "cold",
        who: Who::Anyone,
        on: HINT,
        now: true,
        does: "tells the C compiler that the function is seldom called",
    },
    Row {
        name: "lang",
        who: Who::Lib,
        on: &[On::Fn, On::Method, On::Type, On::Interface, On::Static],
        now: true,
        does: "the compiler knows the declaration by this name, and makes the body of a function that has none",
    },
    Row {
        name: "at_caller",
        who: Who::Lib,
        on: FNS,
        now: true,
        does: "a panic of the function shows the place of its caller: it takes that place as a hidden last parameter",
    },
    Row {
        name: "clones",
        who: Who::Lib,
        on: FNS,
        now: true,
        does: "the function clones values of its type arguments: each must be `Clone`",
    },
    Row {
        name: "no_overflow",
        who: Who::Lib,
        on: FNS,
        now: true,
        does: "promise: no number of the function overflows. A release build leaves the tests out, and the C compiler learns that they hold",
    },
    Row {
        name: "pure",
        who: Who::Lib,
        on: FNS,
        now: true,
        does: "promise: when the first type argument is a text, the call changes nothing and depends only on its arguments and memory. The C function is `pure`",
    },
    Row {
        name: "fresh",
        who: Who::Lib,
        on: FNS,
        now: true,
        does: "promise: what the returned pointer points to is reached only through it. The C function is `malloc`-like",
    },
    Row {
        name: "deprecated",
        who: Who::Anyone,
        on: ALL,
        now: false,
        does: "not yet: a warning at every use",
    },
    Row {
        name: "must_use",
        who: Who::Anyone,
        on: &[On::Fn, On::Method, On::Type],
        now: false,
        does: "not yet: a result left unused is a warning",
    },
    Row {
        name: "allow",
        who: Who::Anyone,
        on: ALL,
        now: false,
        does: "not yet: turns a warning off in the declaration",
    },
    Row {
        name: "bench",
        who: Who::Anyone,
        on: &[On::Test],
        now: false,
        does: "not yet: marks a measurement (§36)",
    },
    Row {
        name: "bits",
        who: Who::Anyone,
        on: &[On::Type, On::Field],
        now: false,
        does: "not yet: a record of bit fields (§27.3)",
    },
    Row {
        name: "pad",
        who: Who::Anyone,
        on: &[On::Type, On::Field],
        now: false,
        does: "not yet: leaves bits out (§27.3)",
    },
    Row {
        name: "entry",
        who: Who::Anyone,
        on: &[On::Fn],
        now: false,
        does: "not yet: the entry point of the `core` tier (§27.2)",
    },
    Row {
        name: "interrupt",
        who: Who::Anyone,
        on: &[On::Fn],
        now: false,
        does: "not yet: a function for an interrupt (§27.2)",
    },
    Row {
        name: "panic",
        who: Who::Anyone,
        on: &[On::Fn],
        now: false,
        does: "not yet: what a panic of the `core` tier calls (§27.2)",
    },
];

/// Looks up `@name`; `None` if the compiler doesn't know it.
pub fn row(name: &str) -> Option<&'static Row> {
    TABLE.iter().find(|r| r.name == name)
}

/// Whether `@name` is reserved for `lib/`. Callers that act on the annotation must
/// still check the declaration's own flag.
pub fn lib_only(name: &str) -> bool {
    row(name).is_some_and(|r| r.who == Who::Lib)
}

/// Renders the table as Markdown for the docs.
pub fn markdown() -> String {
    let mut s = String::from(
        "| Annotation | Who may write it | Before | What the compiler does |\n|---|---|---|---|\n",
    );
    for r in TABLE {
        let who = match r.who {
            Who::Anyone => "any program",
            Who::Lib => "only `lib/` (E0744 elsewhere)",
        };
        let on = if r.on == ALL {
            "anything".to_string()
        } else {
            let names: Vec<&str> = r.on.iter().map(|o| on_name(*o)).collect();
            names.join(", ")
        };
        s.push_str(&format!("| `@{}` | {who} | {on} | {} |\n", r.name, r.does));
    }
    s
}

/// The name of the place, as used in parser messages.
pub fn on_name(o: On) -> &'static str {
    match o {
        On::Fn => "a function",
        On::Method => "a method",
        On::IfaceMethod => "a method of an interface",
        On::ExternBody => "`extern \"C\" fc` with a body",
        On::ExternFn => "a function of C",
        On::ExternBlock => "an `extern` block",
        On::CType => "a type of C",
        On::Type => "a type",
        On::Interface => "an interface",
        On::Static => "a `static`",
        On::Const => "a `const`",
        On::Import => "an import",
        On::Test => "a test",
        On::Field => "a field",
        On::Variant => "a variant",
        On::Param => "a parameter",
        On::Other => "this declaration",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each annotation has exactly one row. Set `ZEX_SHOW_TABLE=1` to print the
    /// table for the docs.
    #[test]
    fn one_row_each() {
        for (i, r) in TABLE.iter().enumerate() {
            assert!(TABLE[..i].iter().all(|x| x.name != r.name), "@{}", r.name);
            assert!(!r.on.is_empty(), "@{}", r.name);
        }
        let md = markdown();
        assert_eq!(md.lines().count(), TABLE.len() + 2);
        if std::env::var_os("ZEX_SHOW_TABLE").is_some() {
            println!("{md}");
        }
    }
}
