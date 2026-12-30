//! Compact S-expression dump of the AST, for the parser tests.

use crate::ast::*;

pub fn module(m: &Module) -> String {
    let parts: Vec<String> = m.items.iter().map(item).collect();
    parts.join("\n")
}

fn join<T>(xs: &[T], f: impl Fn(&T) -> String) -> String {
    xs.iter().map(f).collect::<Vec<_>>().join(" ")
}

pub fn item(it: &Item) -> String {
    let p = if it.is_pub { "pub " } else { "" };
    match &it.kind {
        ItemKind::Import(i) => {
            let path = join(&i.path, |s| s.name.clone());
            match &i.kind {
                ImportKind::Plain => format!("({p}import {path})"),
                ImportKind::Alias(a) => format!("({p}import {path} as {})", a.name),
                ImportKind::Names(ns) => {
                    format!("({p}import {path} {{{}}})", join(ns, |s| s.name.clone()))
                }
            }
        }
        ItemKind::Const(c) => format!("({p}{})", const_decl(c)),
        ItemKind::Fn(f) => format!("({p}{})", fn_decl(f)),
        ItemKind::Type(t) => {
            let body = match &t.body {
                TypeBody::Opaque => "opaque".to_string(),
                TypeBody::Alias {
                    ty: x,
                    where_clause,
                } => match where_clause {
                    Some(w) => format!("= {} where {}", ty(x), expr(w)),
                    None => format!("= {}", ty(x)),
                },
                TypeBody::Members(ms) => join(ms, member),
            };
            let impls = if t.impls.is_empty() {
                String::new()
            } else {
                format!(
                    " : {}",
                    join(&t.impls, |i| {
                        let u = if i.is_unsafe { "unsafe " } else { "" };
                        format!("{u}{}", ty(&i.ty))
                    })
                )
            };
            format!("({p}type {}{impls} {body})", t.name.name)
        }
        ItemKind::Interface(i) => {
            format!(
                "({p}{}interface {} {})",
                if i.is_unsafe { "unsafe " } else { "" },
                i.name.name,
                join(&i.methods, fn_decl)
            )
        }
        ItemKind::Test(t) => format!("(test {:?} {})", t.name, block(&t.body)),
        _ => "(item)".into(),
    }
}

fn const_decl(c: &ConstDecl) -> String {
    match &c.ty {
        Some(t) => format!("const {}: {} = {}", c.name.name, ty(t), expr(&c.value)),
        None => format!("const {} = {}", c.name.name, expr(&c.value)),
    }
}

fn mode(m: Mode) -> &'static str {
    match m {
        Mode::Read => "",
        Mode::Mut => "mut ",
        Mode::Own => "own ",
        Mode::Const => "const ",
    }
}

fn fn_decl(f: &FnDecl) -> String {
    let params = join(&f.params, |p| {
        let mut s = format!("{}{}", mode(p.mode), p.name.name);
        if let Some(t) = &p.ty {
            s.push_str(&format!(": {}", ty(t)));
        }
        if let Some(w) = &p.where_clause {
            s.push_str(&format!(" where {}", expr(w)));
        }
        if let Some(d) = &p.default {
            s.push_str(&format!(" = {}", expr(d)));
        }
        format!("[{s}]")
    });
    let generics = if f.generics.is_empty() {
        String::new()
    } else {
        format!("<{}>", join(&f.generics, |g| g.name.name.clone()))
    };
    let ret = f
        .ret
        .as_ref()
        .map(|r| format!(" -> {}", ret_type(r)))
        .unwrap_or_default();
    let body = f
        .body
        .as_ref()
        .map(|b| format!(" {}", block(b)))
        .unwrap_or_default();
    format!("fn {}{generics} ({params}){ret}{body}", f.name.name)
}

fn ret_type(r: &RetType) -> String {
    match r {
        RetType::Type(t) => ty(t),
        RetType::Bang(_) => "!".into(),
    }
}

fn member(m: &Member) -> String {
    match m {
        Member::Field(f) => field(f),
        Member::Variant(v) => {
            let mut s = format!("| {}", v.name.name);
            if let Some(fs) = &v.fields {
                s.push_str(&format!("({})", join(fs, field)));
            }
            if let Some(e) = &v.value {
                s.push_str(&format!(" = {}", expr(e)));
            }
            format!("({s})")
        }
        Member::Method(f) => format!("({})", fn_decl(f)),
    }
}

fn field(f: &Field) -> String {
    let mut s = format!(
        "{}{}: {}",
        if f.is_pub { "pub " } else { "" },
        f.name.name,
        ty(&f.ty)
    );
    if let Some(w) = &f.where_clause {
        s.push_str(&format!(" where {}", expr(w)));
    }
    if let Some(d) = &f.default {
        s.push_str(&format!(" = {}", expr(d)));
    }
    format!("[{s}]")
}

pub fn ty(t: &TypeExpr) -> String {
    match &t.kind {
        TypeExprKind::Path { segs, args } => {
            let name = segs
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>()
                .join(".");
            if args.is_empty() {
                name
            } else {
                format!(
                    "{name}<{}>",
                    args.iter().map(type_arg).collect::<Vec<_>>().join(", ")
                )
            }
        }
        TypeExprKind::Tuple(xs) => {
            format!("({})", xs.iter().map(ty).collect::<Vec<_>>().join(", "))
        }
        TypeExprKind::Fn { params, ret, .. } => {
            let ps: Vec<String> = params
                .iter()
                .map(|(m, t)| format!("{}{}", mode(*m), ty(t)))
                .collect();
            match ret {
                Some(r) => format!("fn({}) -> {}", ps.join(", "), ret_type(r)),
                None => format!("fn({})", ps.join(", ")),
            }
        }
        TypeExprKind::Optional(x) => format!("{}?", ty(x)),
        TypeExprKind::Result { ok, err } => match err {
            Some(e) => format!("{} ! {}", ty(ok), ty(e)),
            None => format!("{} !", ty(ok)),
        },
        TypeExprKind::Array { elem, len } => format!("[{}; {}]", ty(elem), expr(len)),
        TypeExprKind::Pointer(x) => format!("*{}", ty(x)),
        TypeExprKind::Shared(x) => format!("shared {}", ty(x)),
        TypeExprKind::Weak(x) => format!("weak {}", ty(x)),
        TypeExprKind::Error => "<error>".into(),
    }
}

fn type_arg(a: &TypeArg) -> String {
    match a {
        TypeArg::Type(m, t) => format!("{}{}", mode(*m), ty(t)),
        TypeArg::Expr(e) => expr(e),
    }
}

pub fn block(b: &Block) -> String {
    if b.stmts.is_empty() {
        return "{}".into();
    }
    format!("{{{}}}", join(&b.stmts, stmt))
}

fn use_mode(m: UseMode) -> &'static str {
    match m {
        UseMode::Plain => "",
        UseMode::Mut => "mut ",
        UseMode::Own => "own ",
    }
}

fn value(v: &Value) -> String {
    format!("{}{}", use_mode(v.mode), expr(&v.expr))
}

pub fn stmt(s: &Stmt) -> String {
    match &s.kind {
        StmtKind::Let {
            is_var,
            pat,
            ty: t,
            value: v,
        } => {
            let kw = if *is_var { "var" } else { "let" };
            match t {
                Some(t) => format!("({kw} {}: {} {})", pattern(pat), ty(t), value(v)),
                None => format!("({kw} {} {})", pattern(pat), value(v)),
            }
        }
        StmtKind::Const(c) => format!("({})", const_decl(c)),
        StmtKind::Assign {
            op,
            place,
            value: v,
        } => {
            let o = match op {
                AssignOp::Assign => "=",
                AssignOp::Add => "+=",
                AssignOp::Sub => "-=",
                AssignOp::Mul => "*=",
                AssignOp::Div => "/=",
                AssignOp::Rem => "%=",
                AssignOp::BitAnd => "&=",
                AssignOp::BitOr => "|=",
                AssignOp::BitXor => "^=",
                AssignOp::Shl => "<<=",
                AssignOp::Shr => ">>=",
            };
            format!("({o} {} {})", expr(place), value(v))
        }
        StmtKind::Loop { label, kind, body } => {
            let l = label
                .as_ref()
                .map(|l| format!("{}: ", l.name))
                .unwrap_or_default();
            let head = match kind {
                LoopKind::Infinite => String::new(),
                LoopKind::While(c) => format!(" {}", expr(c)),
                LoopKind::For {
                    binding,
                    tuple,
                    mode: m,
                    iter,
                } => {
                    let names = binding
                        .iter()
                        .map(|b| b.name.name.as_str())
                        .collect::<Vec<_>>();
                    let b = if *tuple {
                        format!("({})", names.join(", "))
                    } else {
                        names.join("")
                    };
                    format!(" {b} in {}{}", use_mode(*m), expr(iter))
                }
            };
            format!("({l}loop{head} {})", block(body))
        }
        StmtKind::Defer(e) => format!("(defer {})", expr(e)),
        StmtKind::Expr(e) => expr(e),
        StmtKind::Error => "<error>".into(),
        _ => "(stmt)".into(),
    }
}

pub fn pattern(p: &Pattern) -> String {
    match &p.kind {
        PatKind::Wild => "_".into(),
        PatKind::Lit(e) => expr(e),
        PatKind::Range { lo, hi, inclusive } => {
            format!(
                "{}{}{}",
                expr(lo),
                if *inclusive { "..=" } else { ".." },
                expr(hi)
            )
        }
        PatKind::None => "none".into(),
        PatKind::Name(n) => n.name.clone(),
        PatKind::Ctor { path, subs, rest } => {
            let name = path
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>()
                .join(".");
            let mut parts: Vec<String> = subs
                .iter()
                .map(|s| match &s.name {
                    Some(n) => format!("{}: {}", n.name, pattern(&s.pat)),
                    None => pattern(&s.pat),
                })
                .collect();
            if *rest {
                parts.push("..".into());
            }
            format!("{name}({})", parts.join(", "))
        }
        PatKind::Tuple(xs) => format!(
            "({})",
            xs.iter().map(pattern).collect::<Vec<_>>().join(", ")
        ),
        PatKind::Error => "<error>".into(),
    }
}

pub fn expr(e: &Expr) -> String {
    match &e.kind {
        ExprKind::Int(v) => v.to_string(),
        ExprKind::Float(v) => format!("{v:?}"),
        ExprKind::Duration(v) => format!("{v}ns"),
        ExprKind::Size(v) => format!("{v}b"),
        ExprKind::Char(c) => format!("{c:?}"),
        ExprKind::Bool(b) => b.to_string(),
        ExprKind::None => "none".into(),
        ExprKind::Str(parts) => {
            let mut s = String::from("(str");
            for p in parts {
                match p {
                    StrPart::Text(t) => s.push_str(&format!(" {t:?}")),
                    StrPart::Interp {
                        expr: x, format, ..
                    } => {
                        if format.is_some() {
                            s.push_str(&format!(" {{{}:fmt}}", expr(x)));
                        } else {
                            s.push_str(&format!(" {{{}}}", expr(x)));
                        }
                    }
                }
            }
            s.push(')');
            s
        }
        ExprKind::CStr(s) => format!("c{s:?}"),
        ExprKind::Name(n) => n.name.clone(),
        ExprKind::SelfValue => "self".into(),
        ExprKind::Tuple(vs) => format!("(tuple {})", join(vs, value)),
        ExprKind::List(vs) => format!("[{}]", join(vs, value)),
        ExprKind::RepeatList { elem, count } => format!("[{}; {}]", expr(elem), expr(count)),
        ExprKind::Map(es) => format!(
            "{{{}}}",
            es.iter()
                .map(|(k, v)| format!("{}: {}", expr(k), value(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        ExprKind::Unary { op, expr: x } => {
            let o = match op {
                UnOp::Neg => "-",
                UnOp::Not => "!",
                UnOp::BitNot => "~",
            };
            format!("({o} {})", expr(x))
        }
        ExprKind::Binary { op, lhs, rhs } => {
            format!("({} {} {})", op.as_str(), expr(lhs), expr(rhs))
        }
        ExprKind::Range { lo, hi, inclusive } => format!(
            "({} {} {})",
            if *inclusive { "..=" } else { ".." },
            lo.as_deref().map(expr).unwrap_or_else(|| "_".into()),
            hi.as_deref().map(expr).unwrap_or_else(|| "_".into())
        ),
        ExprKind::Else { lhs, rhs } => format!("(else {} {})", expr(lhs), expr(rhs)),
        ExprKind::Try(x) => format!("(try {})", expr(x)),
        ExprKind::Shared { own, expr: x } => {
            let o = if own.is_some() { " own" } else { "" };
            format!("(shared{o} {})", expr(x))
        }
        ExprKind::Generic { base, args } => format!(
            "{}<{}>",
            expr(base),
            args.iter().map(type_arg).collect::<Vec<_>>().join(", ")
        ),
        ExprKind::Call { callee, args } => {
            let a: Vec<String> = args
                .iter()
                .map(|a| match &a.name {
                    Some(n) => format!("{}: {}", n.name, value(&a.value)),
                    None => value(&a.value),
                })
                .collect();
            if a.is_empty() {
                format!("(call {})", expr(callee))
            } else {
                format!("(call {} {})", expr(callee), a.join(" "))
            }
        }
        ExprKind::Index { base, index } => format!("(index {} {})", expr(base), value(index)),
        ExprKind::Field { base, name } => format!("(. {} {})", expr(base), name.name),
        ExprKind::SafeField { base, name } => format!("(?. {} {})", expr(base), name.name),
        ExprKind::DotIndex { base, args } => format!("(.[] {} {})", expr(base), join(args, expr)),
        ExprKind::As { expr: x, ty: t } => format!("(as {} {})", expr(x), ty(t)),
        ExprKind::If { cond, then, els } => match els {
            Some(e) => format!("(if {} {} {})", expr(cond), block(then), expr(e)),
            None => format!("(if {} {})", expr(cond), block(then)),
        },
        ExprKind::Match {
            mode: m,
            scrutinee,
            arms,
        } => {
            let a = join(arms, |a| {
                let pats = a.pats.iter().map(pattern).collect::<Vec<_>>().join(" | ");
                match &a.guard {
                    Some(g) => format!("[{pats} if {} => {}]", expr(g), expr(&a.body)),
                    None => format!("[{pats} => {}]", expr(&a.body)),
                }
            });
            format!("(match {}{} {a})", use_mode(*m), expr(scrutinee))
        }
        ExprKind::Block(b) => block(b),
        ExprKind::Closure {
            is_own,
            params,
            ret,
            body,
        } => {
            let ps = join(params, |p| match &p.ty {
                Some(t) => format!("{}{}: {}", mode(p.mode), p.name.name, ty(t)),
                None => format!("{}{}", mode(p.mode), p.name.name),
            });
            let r = ret
                .as_ref()
                .map(|r| format!(" -> {}", ret_type(r)))
                .unwrap_or_default();
            let own = if *is_own { "own " } else { "" };
            format!("({own}fn ({ps}){r} {})", block(body))
        }
        ExprKind::Return(x) => match x {
            Some(x) => format!("(return {})", expr(x)),
            None => "(return)".into(),
        },
        ExprKind::Fail(x) => format!("(fail {})", expr(x)),
        ExprKind::Break(l) => match l {
            Some(l) => format!("(break {})", l.name),
            None => "(break)".into(),
        },
        ExprKind::Continue(l) => match l {
            Some(l) => format!("(continue {})", l.name),
            None => "(continue)".into(),
        },
        ExprKind::Error => "<error>".into(),
        _ => "(expr)".into(),
    }
}
