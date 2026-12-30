//! Resolves the packages a command builds with (spec §38.3).

use std::path::Path;

use zex_check::{Mode, Package};
use zex_pkg::{Options, Problem, Resolved};

use crate::{cmd_pkg, said, sort_diags, Target};

/// Strips `--locked`, `--offline` and `--max-size` from a build command's arguments,
/// leaving anything after `--` alone. Returns a message if one is malformed.
pub fn take_flags(args: &mut Vec<String>) -> Result<Options, &'static str> {
    let mut o = Options::from_env();
    let end = args.iter().position(|a| a == "--").unwrap_or(args.len());
    let after = args.split_off(end);
    if let Some(i) = args.iter().position(|a| a == "--max-size") {
        let n = args.get(i + 1).and_then(|n| cmd_pkg::size(n));
        o.max_bytes = n.ok_or("`--max-size` takes a size such as `500mb`")?;
        args.drain(i..i + 2);
    }
    args.retain(|a| {
        match a.as_str() {
            "--locked" => o.locked = true,
            "--offline" => o.offline = true,
            _ => return true,
        }
        false
    });
    args.extend(after);
    Ok(o)
}

/// Resolves the dependencies `p` needs in order to build `target`, a path inside
/// it. On `Err` the diagnostics have already been printed. An existing `zex.lock`
/// is read even if there are no dependencies, so a broken one gets reported.
pub fn needs(target: &Path, p: &Package, mode: Mode, o: &Options) -> Result<Option<Resolved>, u8> {
    let none = p.manifest.dependencies.is_empty() && !o.locked;
    if none && p.dir.join("zex.lock").symlink_metadata().is_err() {
        return Ok(None);
    }
    let test = || {
        target
            .canonicalize()
            .is_ok_and(|t| t.starts_with(p.dir.join("tests")))
    };
    let dev = mode == Mode::Test || test();
    match zex_pkg::resolve(&p.dir, &p.manifest, dev, o) {
        Ok(r) => {
            for n in &r.notes {
                eprintln!("note: {n}");
            }
            Ok((!none).then_some(r))
        }
        Err(e) => {
            match e {
                Problem::At(sm, mut diags) => {
                    sort_diags(&mut diags);
                    said::show(&sm, &diags);
                    said::count(&diags);
                }
                Problem::Plain {
                    code,
                    message,
                    help,
                } => said::error(Some(code), &message, help.as_deref()),
            }
            Err(2)
        }
    }
}

/// `zex check --strict`: lists the packages that contain `unsafe`.
pub fn list_unsafe(t: &mut Target) {
    let Some(r) = &mut t.needs else { return };
    r.scan();
    let all = r.graph.packages.iter().zip(&r.can).skip(1);
    for (n, _) in all.filter(|(_, c)| c.unsafe_code) {
        let m = &n.manifest;
        eprintln!("{} {} has `unsafe`", m.name, m.version);
    }
}
