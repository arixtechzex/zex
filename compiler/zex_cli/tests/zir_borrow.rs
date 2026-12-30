//! The second ownership check, the one on ZIR, tested on its own: errors from the first check
//! are ignored, and `zex_own` is only asked for the facts it computes.
//!
//! - `tests/zir_borrow/<name>.zex`: the first line is `//! <text>`. The ZIR check must
//!   reject the program with that text. A program `ok_<name>.zex` has no such line and is
//!   accepted. The type checker already rejects those listed in
//!   `tests/zir_borrow/checker_refuses.txt`, so for them its errors about borrowing closures
//!   are skipped. A line in a rejected program may end in `// control: <line>`. With that
//!   line in its place the program is safe and must be accepted, which shows that the
//!   rejection comes from this line and nothing else.
//! - the programs in `tests/attack/*.zexs` that `zex_own` rejects: the ZIR check must reject
//!   them too, except for those in `tests/zir_borrow/not_refused.txt`.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use zex_check::Mode;
use zex_syntax::build::BuildCfg;

/// Which type checker errors a test skips, to see the ZIR check reject a program on its own.
#[derive(Clone, Copy, PartialEq)]
enum Skip {
    Nothing,
    /// The early errors about views: E0726, E0727.
    Views,
    /// A borrowing closure given to something that keeps it: E0510, E0703.
    Closures,
    /// Values that aren't `Send`: E0417, E0436, E0850, E0854.
    Sends,
}

mod common;

fn root() -> PathBuf {
    common::gate_env();
    let here = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    here.canonicalize().unwrap()
}

/// Runs both checks on a program. Returns the error codes of the first and the messages of the
/// second, or `None` if the program fails before that.
fn both(file: &Path) -> Option<(Vec<String>, Vec<String>)> {
    both_cfg(file, true, Skip::Nothing)
}

/// The names in a list file in `tests/zir_borrow/`: the first word of each line.
fn listed(list: &Path) -> BTreeSet<String> {
    fs::read_to_string(list)
        .unwrap()
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| l.split_whitespace().next().unwrap().to_string())
        .collect()
}

/// Like `both`, with or without inlining of calls, and with some type checker errors skipped so
/// that the ZIR check has to reject alone.
fn both_cfg(file: &Path, inline: bool, skip: Skip) -> Option<(Vec<String>, Vec<String>)> {
    both_how(file, inline, skip, false, false)
}

/// Like `both_cfg`, but evaluates the arguments of a call that takes a body only when it runs.
fn both_late(file: &Path, inline: bool) -> Option<(Vec<String>, Vec<String>)> {
    both_how(file, inline, Skip::Nothing, true, false)
}

/// Like `both_cfg`, but the copy that the second check reads has the wrong paths removed.
fn both_joined_wrongly(file: &Path, inline: bool) -> Option<(Vec<String>, Vec<String>)> {
    both_how(file, inline, Skip::Nothing, false, true)
}

fn both_how(
    file: &Path,
    inline: bool,
    skip: Skip,
    late: bool,
    wrongly: bool,
) -> Option<(Vec<String>, Vec<String>)> {
    let file = file.to_path_buf();
    let run = move || {
        #[cfg(feature = "internal-switches")]
        {
            zex_zir::inline_nothing(!inline);
            zex_check::skip_early_views(skip == Skip::Views);
            zex_check::skip_closure_escapes(skip == Skip::Closures);
            zex_check::skip_sends(skip == Skip::Sends);
            zex_zir::late_arguments(late);
            zex_zir::join_wrongly(wrongly);
        }
        // These switches exist only in test builds.
        #[cfg(not(feature = "internal-switches"))]
        assert!(
            inline && skip == Skip::Nothing && !late && !wrongly,
            "needs `--features internal-switches`"
        );
        let cfg = BuildCfg::default();
        let from = zex_check::Sources {
            files: &zex_check::Disk,
            graph: None,
            parsed: None,
        };
        let (loaded, diags) = zex_check::load_program(&file, None, from, Mode::Run, cfg).ok()?;
        if diags.has_errors() {
            return None;
        }
        let p = zex_check::check(loaded, Mode::Run).0.ok()?;
        let (facts, own) = zex_own::check(&p);
        let codes = own.list().iter().filter(|d| d.is_error());
        let codes = codes.map(|d| d.code.to_string()).collect();
        let zir = match zex_zir::lower(&p, &facts) {
            Ok(m) => zex_zir::verify(&p, &m).err(),
            Err(e) => Some(e),
        };
        let zir = match zir {
            None => Vec::new(),
            Some(zex_zir::Failed::Bugs(errs)) => errs,
            Some(zex_zir::Failed::TooMuch(d)) => vec![format!("{d:?}")],
            // Includes other problems reported on the same line (E0737).
            Some(zex_zir::Failed::Refused(ds)) => ds
                .iter()
                .map(|d| format!("{} {} {}", d.code, d.label, d.notes.join(" ")))
                .collect(),
        };
        Some((codes, zir))
    };
    let t = std::thread::Builder::new().stack_size(256 << 20);
    t.spawn(run).unwrap().join().unwrap()
}

/// The program with every line that has a control replaced by it, or `None` if there is none.
fn control(text: &str) -> Option<String> {
    let mut some = false;
    let lines = text.lines().map(|l| match l.split_once("// control: ") {
        Some((_, c)) => {
            some = true;
            c
        }
        None => l,
    });
    let s = lines.collect::<Vec<_>>().join("\n") + "\n";
    some.then_some(s)
}

#[test]
fn zir_borrow_programs() {
    let dir = root().join("tests/zir_borrow");
    let mut refused = listed(&dir.join("checker_refuses.txt"));
    let mut failures = Vec::new();
    let (mut count, mut controls) = (0, 0);
    let tmp = std::env::temp_dir().join(format!("zex_zir_control_{}", std::process::id()));
    fs::create_dir_all(&tmp).unwrap();
    let mut files: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    files.sort();
    for p in files {
        if p.extension().is_none_or(|e| e != "zex") {
            continue;
        }
        count += 1;
        let name = p.file_stem().unwrap().to_string_lossy().to_string();
        let text = fs::read_to_string(&p).unwrap();
        let want = text.lines().next().and_then(|l| l.strip_prefix("//! "));
        assert!(
            want.is_none() == name.starts_with("ok_"),
            "{name}: the first line"
        );
        let mut said = both(&p);
        if refused.remove(&name) {
            if said.is_some() {
                let list = "checker_refuses.txt";
                failures.push(format!("{name}: take it out of {list}, it comes this far"));
            }
            // Without the feature we can only check that the program is rejected.
            if cfg!(not(feature = "internal-switches")) {
                continue;
            }
            said = both_cfg(&p, true, Skip::Closures);
        }
        match (said, want) {
            (None, _) => failures.push(format!("{name}: is no program")),
            (Some((own, zir)), None) => {
                if !own.is_empty() || !zir.is_empty() {
                    failures.push(format!("{name}: refused: {own:?} {zir:#?}"));
                }
            }
            (Some((_, zir)), Some(want)) => {
                if !zir.iter().any(|m| m.contains(want)) {
                    failures.push(format!("{name}: want `{want}`, got {zir:#?}"));
                }
            }
        }
        if let Some(text) = control(&text) {
            controls += 1;
            let file = tmp.join(format!("{name}.zex"));
            fs::write(&file, text).unwrap();
            match both(&file) {
                None => failures.push(format!("{name}: the control is no program")),
                Some((_, zir)) if !zir.is_empty() => {
                    failures.push(format!("{name}: the control is refused: {zir:#?}"));
                }
                Some(_) => {}
            }
        }
    }
    let _ = fs::remove_dir_all(&tmp);
    // Losing programs from the directory must not go unnoticed. The minimum counts in this file
    // are what we had when they were last set; raise them when adding programs.
    assert!(count >= 538, "only {count} programs in {}", dir.display());
    assert!(
        controls >= 42,
        "only {controls} controls in {}",
        dir.display()
    );
    failures.extend(refused.iter().map(|n| format!("{n}: no such program")));
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    println!("{count} programs, {controls} controls");
}

/// Values that aren't `Send` stay in their task even if the type checker doesn't complain:
/// `tests/zir_send/<name>.zex`, in the same format as `tests/zir_borrow/`. The type checker
/// rejects all of them first, except those named `ok_`.
#[test]
fn zir_send_programs() {
    let dir = root().join("tests/zir_send");
    let mut failures = Vec::new();
    let mut count = 0;
    for e in fs::read_dir(&dir).unwrap() {
        let p = e.unwrap().path();
        count += 1;
        let name = p.file_stem().unwrap().to_string_lossy().to_string();
        let text = fs::read_to_string(&p).unwrap();
        let want = text.lines().next().and_then(|l| l.strip_prefix("//! "));
        assert!(want.is_none() == name.starts_with("ok_"), "{name}");
        match (both(&p), want) {
            (None, Some(_)) => {}
            (Some((own, zir)), None) if own.is_empty() && zir.is_empty() => {}
            (said, _) => failures.push(format!("{name}: the two checks together: {said:#?}")),
        }
        // Without the feature we can only check that the program is rejected.
        let (Some(want), true) = (want, cfg!(feature = "internal-switches")) else {
            continue;
        };
        match both_cfg(&p, true, Skip::Sends) {
            Some((_, zir)) if zir.iter().any(|m| m.contains(want)) => {}
            said => failures.push(format!("{name}: want `{want}`, got {said:#?}")),
        }
    }
    assert!(count >= 19, "only {count} programs in {}", dir.display());
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    println!("{count} programs");
}

#[test]
fn zir_borrow_attacks() {
    let list = root().join("tests/zir_borrow/not_refused.txt");
    let listed = listed(&list);
    let tmp = std::env::temp_dir().join(format!("zex_zir_borrow_{}", std::process::id()));
    fs::create_dir_all(&tmp).unwrap();
    let mut work = Vec::new();
    for e in fs::read_dir(root().join("tests/attack")).unwrap() {
        let p = e.unwrap().path();
        let group = p.file_stem().unwrap().to_string_lossy().to_string();
        let text = fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
        for part in text.split("//# ").skip(1) {
            let (name, body) = part.split_once('\n').unwrap_or((part, ""));
            // Only programs that `zex_own` rejects.
            if body.lines().any(|l| l.starts_with("//! E07")) {
                work.push((format!("{group}/{}", name.trim()), body.to_string()));
            }
        }
    }
    work.sort();
    assert!(work.len() >= 1204, "only {} programs", work.len());
    let next = std::sync::atomic::AtomicUsize::new(0);
    let through = std::sync::Mutex::new(BTreeSet::new());
    // Programs that fail before these checks tell us nothing here.
    let dropped = std::sync::Mutex::new(BTreeSet::new());
    let threads = common::jobs();
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some((name, body)) = work.get(i) else {
                    break;
                };
                let file = tmp.join(format!("p{i}.zex"));
                fs::write(&file, body).unwrap();
                if let Some((own, zir)) = both(&file) {
                    if !own.is_empty() && zir.is_empty() {
                        through.lock().unwrap().insert(name.clone());
                    }
                } else {
                    dropped.lock().unwrap().insert(name.clone());
                }
            });
        }
    });
    let _ = fs::remove_dir_all(&tmp);
    let through = through.into_inner().unwrap();
    let dropped = dropped.into_inner().unwrap();
    println!("{} programs, {} not checked", work.len(), dropped.len());
    // Programs that the type checker rejects (E0726, E0727, E0730, ...) don't test borrow
    // checking, so only programs seen by both checks count.
    let checked = work.len() - dropped.len();
    assert!(
        checked >= 966,
        "only {checked} programs reach both borrow checks"
    );
    let new: Vec<_> = through.difference(&listed).cloned().collect();
    assert!(
        new.is_empty(),
        "ZIR does not refuse these programs of tests/attack, which `zex_own` refuses. Is \
         what they compile to harmless? Then say so in {}:\n{}",
        list.display(),
        new.join("\n")
    );
    let old: Vec<_> = listed.difference(&through).cloned().collect();
    assert!(
        old.is_empty(),
        "refused by now, or gone: take these out of {}:\n{}",
        list.display(),
        old.join("\n")
    );
}

/// Inlining a call must never change whether a program is judged safe. Every
/// program in `tests/zir_borrow/` and `tests/attack/` is lowered a second time
/// without inlining, and the second check must reject it exactly when it does
/// with inlining. The exceptions are in `tests/zir_borrow/inline_stricter.txt`:
/// `zex_own` rejects those, and only the inlined code shows the second check
/// that the call does no harm.
#[test]
#[cfg_attr(
    not(feature = "internal-switches"),
    ignore = "needs `--features internal-switches` (rule 49)"
)]
fn zir_borrow_inline_off() {
    let refused = listed(&root().join("tests/zir_borrow/checker_refuses.txt"));
    let list = root().join("tests/zir_borrow/inline_stricter.txt");
    let listed = listed(&list);
    let tmp = std::env::temp_dir().join(format!("zex_zir_inline_{}", std::process::id()));
    fs::create_dir_all(&tmp).unwrap();
    let mut work: Vec<(String, PathBuf)> = Vec::new();
    let mut files: Vec<_> = fs::read_dir(root().join("tests/zir_borrow"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "zex"))
        .collect();
    files.sort();
    for p in files {
        let name = p.file_stem().unwrap().to_string_lossy().to_string();
        work.push((format!("zir_borrow/{name}"), p));
    }
    let mut groups: Vec<_> = fs::read_dir(root().join("tests/attack"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    groups.sort();
    for p in groups {
        let group = p.file_stem().unwrap().to_string_lossy().to_string();
        let text = fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
        for part in text.split("//# ").skip(1) {
            let (name, body) = part.split_once('\n').unwrap_or((part, ""));
            let file = tmp.join(format!("p{}.zex", work.len()));
            fs::write(&file, body).unwrap();
            work.push((format!("{group}/{}", name.trim()), file));
        }
    }
    assert!(work.len() >= 3650, "only {} programs", work.len());
    let next = std::sync::atomic::AtomicUsize::new(0);
    let wrong = std::sync::Mutex::new(BTreeSet::new());
    let stricter = std::sync::Mutex::new(BTreeSet::new());
    let threads = common::jobs();
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some((name, file)) = work.get(i) else {
                    break;
                };
                // Programs that the type checker rejects are lowered too, if listed.
                let closures = name
                    .strip_prefix("zir_borrow/")
                    .is_some_and(|n| refused.contains(n));
                let skip = match closures {
                    true => Skip::Closures,
                    false => Skip::Nothing,
                };
                let on = both_cfg(file, true, skip);
                let off = both_cfg(file, false, skip);
                let say = |r: &Option<(Vec<String>, Vec<String>)>| match r {
                    None => "is no program",
                    Some((_, zir)) if zir.is_empty() => "not refused",
                    Some(_) => "refused",
                };
                let (a, b) = (say(&on), say(&off));
                if a == b {
                    continue;
                }
                let own = on.as_ref().is_some_and(|(own, _)| !own.is_empty());
                if (a, b) == ("not refused", "refused") && own && listed.contains(name) {
                    stricter.lock().unwrap().insert(name.clone());
                } else {
                    let line = format!("{name}: inlined {a}, not inlined {b}");
                    wrong.lock().unwrap().insert(line);
                }
            });
        }
    });
    let _ = fs::remove_dir_all(&tmp);
    let wrong = wrong.into_inner().unwrap();
    assert!(
        wrong.is_empty(),
        "the second check of borrows says another thing when no call is inlined (rule 44):\n{}",
        wrong.into_iter().collect::<Vec<_>>().join("\n")
    );
    let stricter = stricter.into_inner().unwrap();
    let old: Vec<_> = listed.difference(&stricter).cloned().collect();
    assert!(
        old.is_empty(),
        "the same with and without inlining by now, or gone: take these out of {}:\n{}",
        list.display(),
        old.join("\n")
    );
    println!("{} programs", work.len());
}

/// Each program in `tests/zir_borrow/views/` puts a view where none is allowed. The first
/// line is `//! <text>`. Normally the program is rejected. With the type checker's early
/// errors about views skipped, the ZIR check has to reject it alone, with that text, both
/// with calls inlined and without.
#[test]
#[cfg_attr(
    not(feature = "internal-switches"),
    ignore = "needs `--features internal-switches` (rule 49)"
)]
fn views_refused_without_the_checker() {
    let dir = root().join("tests/zir_borrow/views");
    let mut files: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "zex"))
        .collect();
    files.sort();
    let mut failures = Vec::new();
    for p in &files {
        let name = p.file_stem().unwrap().to_string_lossy().to_string();
        let text = fs::read_to_string(p).unwrap();
        let Some(want) = text.lines().next().and_then(|l| l.strip_prefix("//! ")) else {
            failures.push(format!("{name}: the first line"));
            continue;
        };
        if let Some((own, zir)) = both_cfg(p, true, Skip::Nothing) {
            if own.is_empty() && zir.is_empty() {
                failures.push(format!("{name}: accepted"));
            }
        }
        // With and without inlining, because the check of the types must not depend
        // on what a call is seen to do.
        for inline in [true, false] {
            match both_cfg(p, inline, Skip::Views) {
                None => failures.push(format!(
                    "{name}: refused by the checker without E0726, E0727"
                )),
                Some((_, zir)) => {
                    if !zir.iter().any(|m| m.contains(want)) {
                        let how = if inline { "inlined" } else { "not inlined" };
                        failures.push(format!("{name} ({how}): want `{want}`, got {zir:#?}"));
                    }
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert!(files.len() >= 77, "only {} programs", files.len());
    println!("{} programs", files.len());
}

/// The same programs next to a task. If a program has tasks, interface values are moved to other
/// memory, and the function table of a view has no entry for that, since an owned interface
/// value never contains a view (`L::move_glue`). So the ZIR check alone must reject everything
/// here that it rejects without the task, with the same text.
#[test]
#[cfg_attr(
    not(feature = "internal-switches"),
    ignore = "needs `--features internal-switches` (rule 49)"
)]
fn views_refused_beside_a_task() {
    let out = Path::new(env!("CARGO_TARGET_TMPDIR")).join("zex-views-task");
    let _ = fs::remove_dir_all(&out);
    fs::create_dir_all(&out).unwrap();
    let mut files: Vec<_> = fs::read_dir(root().join("tests/zir_borrow/views"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "zex"))
        .collect();
    files.sort();
    let (mut failures, mut owned) = (Vec::new(), 0);
    for p in &files {
        let name = p.file_stem().unwrap().to_string_lossy().to_string();
        let text = fs::read_to_string(p).unwrap();
        let want = text.lines().next().and_then(|l| l.strip_prefix("//! "));
        let (Some(want), 1) = (want, text.matches("fc main() {").count()) else {
            failures.push(format!("{name}: the first line, or no `fc main() {{`"));
            continue;
        };
        let task = "fc zz_one(): int { 1 }\nfc main() {\n    fix zz = spawn zz_one()\n    \
                    print(zz.wait() else 0)\n";
        let at = out.join(format!("{name}.zex"));
        fs::write(&at, text.replace("fc main() {", task)).unwrap();
        for inline in [true, false] {
            match both_cfg(&at, inline, Skip::Views) {
                None => failures.push(format!("{name}: refused by the checker")),
                Some((_, zir)) if zir.iter().any(|m| m.contains(want)) => {
                    owned += usize::from(want == "E0726");
                }
                Some((_, zir)) => failures.push(format!(
                    "{name} (inlined: {inline}): want `{want}`, got {zir:#?}"
                )),
            }
        }
    }
    // Also every case in `tests/attack/m2_view_moves.zexs`, all of them next to a task, that the
    // type checker rejects only because of the view.
    let text = fs::read_to_string(root().join("tests/attack/m2_view_moves.zexs")).unwrap();
    let mut ways = 0;
    for part in text.split("\n//# ").skip(1) {
        let (name, program) = part.split_once('\n').unwrap();
        let codes: Vec<&str> = program
            .lines()
            .map_while(|l| l.strip_prefix("//! "))
            .map(|l| &l[..5])
            .collect();
        if codes.iter().any(|c| *c != "E0726" && *c != "E0727") {
            continue;
        }
        ways += 1;
        let at = out.join(format!("way_{name}.zex"));
        fs::write(&at, program).unwrap();
        for inline in [true, false] {
            match both_cfg(&at, inline, Skip::Views) {
                None => failures.push(format!("{name}: refused by the checker")),
                Some((_, zir)) if zir.iter().any(|m| m.contains(codes[0])) => {}
                Some((_, zir)) => failures.push(format!(
                    "{name} (inlined: {inline}): want `{}`, got {zir:#?}",
                    codes[0]
                )),
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert!(files.len() >= 77, "only {} programs", files.len());
    assert!(owned >= 40, "only {owned} times E0726");
    assert!(ways >= 28, "only {ways} ways");
    println!("{} programs, {owned} times E0726, {ways} ways", files.len());
}

/// A call that takes a body evaluates its arguments before it creates the body's
/// environment. The programs in `tests/zir_borrow/late/` are correct. If the argument is
/// instead taken when the call runs, the body can change what the call already holds.
/// The second check must then reject each of them, with calls inlined (only `rooms.rs`
/// detects it there) and without.
#[test]
#[cfg_attr(
    not(feature = "internal-switches"),
    ignore = "needs `--features internal-switches` (rule 49)"
)]
fn arguments_taken_late() {
    let dir = root().join("tests/zir_borrow/late");
    let mut files: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "zex"))
        .collect();
    files.sort();
    let mut failures = Vec::new();
    for p in &files {
        let name = p.file_stem().unwrap().to_string_lossy().to_string();
        for inline in [true, false] {
            let how = if inline { "inlined" } else { "not inlined" };
            match both_cfg(p, inline, Skip::Nothing) {
                Some((own, zir)) if own.is_empty() && zir.is_empty() => {}
                r => failures.push(format!("{name} ({how}): refused as it is: {r:#?}")),
            }
            let want = "whose value was taken out";
            match both_late(p, inline) {
                Some((own, zir)) if own.is_empty() && zir.iter().any(|m| m.contains(want)) => {}
                r => failures.push(format!("{name} ({how}, late): want `{want}`, got {r:#?}")),
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert!(files.len() >= 8, "only {} programs", files.len());
    println!("{} programs", files.len());
}

/// The second check reads a copy of each function without the paths that can never run
/// (`zex_zir/src/known_way.rs`), while code is generated from the original. A mistake there
/// would be a hole in the check that no generated code reveals.
///
/// - The programs `tests/fail/08_known_way_*.zex`, one per form, are rejected only by this
///   check, for a mistake on the path that is taken. If the wrong path is dropped, each of them
///   is accepted, so they would expose such a bug.
/// - `tests/run/s08_and_or_*.zex` are correct and accepted, with calls inlined or not.
#[test]
#[cfg_attr(
    not(feature = "internal-switches"),
    ignore = "needs `--features internal-switches` (rule 49)"
)]
fn joined_wrongly_is_seen() {
    let of = |dir: &str, start: &str| {
        let mut files: Vec<_> = fs::read_dir(root().join(dir))
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|e| e == "zex"))
            .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with(start))
            .collect();
        files.sort();
        files
    };
    let (bad, good) = (
        of("tests/fail", "08_known_way_"),
        of("tests/run", "s08_and_or_"),
    );
    let mut failures = Vec::new();
    for inline in [true, false] {
        let how = if inline { "inlined" } else { "not inlined" };
        for p in &bad {
            let name = p.file_stem().unwrap().to_string_lossy().to_string();
            match both_cfg(p, inline, Skip::Nothing) {
                Some((own, zir))
                    if own.is_empty() && zir.iter().any(|m| m.starts_with("E0737")) => {}
                r => failures.push(format!("{name} ({how}): want E0737, got {r:#?}")),
            }
            match both_joined_wrongly(p, inline) {
                Some((own, zir)) if own.is_empty() && zir.is_empty() => {}
                r => failures.push(format!("{name} ({how}): a wrong join is not seen: {r:#?}")),
            }
        }
        for p in &good {
            let name = p.file_stem().unwrap().to_string_lossy().to_string();
            match both_cfg(p, inline, Skip::Nothing) {
                Some((own, zir)) if own.is_empty() && zir.is_empty() => {}
                r => failures.push(format!("{name} ({how}): refused: {r:#?}")),
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert!(
        bad.len() >= 4 && good.len() >= 2,
        "{} and {} programs",
        bad.len(),
        good.len()
    );
    println!("{} programs", bad.len() + good.len());
}

/// A closure passed to `map` that loops over a `Seq`. Covers every way to give the result
/// (returned from the loop, returned after it, as the last expression), results that own memory
/// and results that don't, a variable read before or after it is assigned again, the loop
/// inlined or not, and one closure or two nested. Only a list read after it was given away is an
/// error, because `str`, `int` and a pair are `Copy`.
#[test]
fn closures_with_a_loop_that_give_a_result() {
    const HEAD: &str = "fc one(): Seq<int> { yield 2 }
fc again(n: int): Seq<int> { if n > 0 { loop x in again(n - 1) { yield x }; if n == 1 { yield 2 } } }
fc eat(own l: [int]) { }
fc take(own s: str) { }
fc pair(p: (int, int)) { }
fc note(n: int) { }
";
    // The type, a value, one made in the loop, code that consumes `r`, and how it is passed on.
    let kinds = [
        ("[int]", "[0]", "[x + z]", "eat(own r)", "q.clone()"),
        ("str", "\"none\"", "\"{x + z}\"", "take(own r)", "q"),
        ("(int, int)", "(0, 0)", "(x, z)", "pair(r)", "q"),
        ("int", "0", "x + z", "note(r)", "q"),
    ];
    let dir = std::env::temp_dir().join(format!("zex-zir-closures-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let (mut count, mut wrong, mut failures) = (0, 0, Vec::new());
    for (ty, none, made, take, on) in kinds {
        for walk in ["one()", "again(2)"] {
            let set = format!("var r = {none}");
            let after = [
                format!("loop x in {walk} {{ return {made} }}\n{none}"),
                format!("{set}\nloop x in {walk} {{ r = {made} }}\nreturn r"),
                format!("{set}\nloop x in {walk} {{ r = {made} }}\nr"),
            ];
            let gone = format!("{set}\n{take}");
            let before = [
                format!("{gone}\nloop x in {walk} {{ if x == z {{ return r }} }}\n{none}"),
                format!("{gone}\nloop x in {walk} {{ print(r); r = {made} }}\nreturn r"),
                format!("{gone}\nloop x in {walk} {{ if x == 9 {{ r = {made} }} }}\nr"),
            ];
            let all = after.iter().map(|b| (b, false));
            let all = all.chain(before.iter().map(|b| (b, ty == "[int]")));
            for (body, is_wrong) in all {
                let inner = format!("one().map(fc(z): {ty} {{\n{body}\n}})");
                let outer = format!(
                    "one().map(fc(y): {ty} {{\nloop q in {inner} {{ return {on} }}\n{none}\n}})"
                );
                for call in [inner, outer] {
                    count += 1;
                    wrong += is_wrong as usize;
                    let file = dir.join(format!("c{count}.zex"));
                    let text = format!("{HEAD}fc main() {{\nloop s in {call} {{ print(s) }}\n}}\n");
                    fs::write(&file, &text).unwrap();
                    let ways: &[bool] = match cfg!(feature = "internal-switches") {
                        true => &[true, false],
                        false => &[true],
                    };
                    for &inline in ways {
                        let Some((own, zir)) = both_cfg(&file, inline, Skip::Nothing) else {
                            failures.push(format!("no program:\n{text}"));
                            continue;
                        };
                        let taken = zir.iter().any(|m| m.contains("whose value was taken out"));
                        let right = match is_wrong {
                            true => own.iter().all(|c| c == "E0701") && !own.is_empty() && taken,
                            false => own.is_empty() && zir.is_empty(),
                        };
                        if !right {
                            failures.push(format!("inline {inline}: {own:?} {zir:#?}\n{text}"));
                        }
                    }
                }
            }
        }
    }
    let _ = fs::remove_dir_all(&dir);
    assert_eq!((count, wrong), (96, 12));
    assert!(
        failures.is_empty(),
        "{} of them:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
