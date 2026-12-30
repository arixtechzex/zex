//! `zex bindgen <file.h>` (spec §23).

use std::io::Write;

use zex_bindgen::Options;

use crate::cmd_pkg::plain;
use crate::{system, usage_error, VERSION};

pub fn run(args: &[String]) -> u8 {
    let mut o = Options {
        verify: true,
        command: format!("zex bindgen {}", args.join(" ")),
        version: VERSION.into(),
        env: Some(zex_build::target::tool_env()),
        stopped: Some(|cc, status, said| {
            let doing = "while it read the header";
            let s = *zex_build::stopped::stopped(cc, doing, status, said)?;
            let s = match zex_bindgen::memory_limit() {
                Some(most) => s.limited(most, "`zex bindgen`"),
                None => s,
            };
            Some(zex_bindgen::Problem {
                code: "E1131",
                message: zex_syntax::diag::plain(&s.note()),
                help: Some(s.help()),
            })
        }),
        ..Options::default()
    };
    let (mut headers, mut target) = (Vec::new(), None);
    let mut it = args.iter();
    while let Some(x) = it.next() {
        // `-I dir`, `-Idir`, `-D X=1`, same as a C compiler.
        if x.starts_with("-I") || x.starts_with("-D") {
            o.cflags.push(x.clone());
            if x.len() == 2 {
                o.cflags.extend(it.next().cloned());
            }
            continue;
        }
        let to = match x.as_str() {
            "--link" => &mut o.link,
            "--include" => &mut o.include,
            "--allow" => &mut o.allow,
            "--block" => &mut o.block,
            "--enum-choice" => &mut o.enum_choice,
            "--no-verify" => {
                o.verify = false;
                continue;
            }
            "--target" => {
                target = it.next().cloned();
                if target.is_none() {
                    return usage_error("`--target` takes a name; see `zex doctor`");
                }
                continue;
            }
            x if x.starts_with('-') => {
                return usage_error(&format!("unknown option `{x}` of `zex bindgen`"))
            }
            x => {
                headers.push(x.to_string());
                continue;
            }
        };
        match it.next() {
            Some(v) => to.push(v.clone()),
            None => return usage_error(&format!("`{x}` takes a value")),
        }
    }
    // Same character set as `@link`.
    let fits = |c: char| c.is_ascii_alphanumeric() || "_-+.".contains(c);
    let bad = |l: &&String| l.is_empty() || l.starts_with('-') || !l.chars().all(fits);
    if o.link.iter().any(|l| bad(&l)) {
        return usage_error("`--link` takes the name of a library, such as `sqlite3`");
    }
    let [header] = &headers[..] else {
        return usage_error("`zex bindgen` takes one header");
    };
    o.header = header.into();
    match zex_build::target::cc_for(target.as_deref(), false) {
        Ok(cc) => {
            o.cflags.splice(0..0, cc.args);
            // `sdk` means zex bypasses `xcrun` and sets `SDKROOT` itself. Bindgen spawns the
            // compiler on its own, so go through `cc` instead.
            o.cc = if cc.sdk.is_some() {
                "cc".into()
            } else {
                cc.path
            };
        }
        Err(e) => {
            eprintln!("error: {e}");
            return 2;
        }
    }
    match zex_bindgen::run(&o) {
        Ok(x) => {
            eprint!("{}", x.summary);
            match std::io::stdout().write_all(x.text.as_bytes()) {
                Ok(()) => 0,
                Err(_) => 2,
            }
        }
        Err(p) => {
            let install = system::for_header(&p.message)
                .filter(|_| p.code == "E1201" && system::here(target.as_deref()));
            let help = system::with(install, p.help.as_deref());
            eprint!("{}", plain(p.code, &p.message, help.as_deref()));
            2
        }
    }
}
