//! `zex lsp` (spec §39.7).

use std::io::{stdin, stdout, BufReader};

use zex_pkg::Options;

use crate::{usage_error, STACK_SIZE, VERSION};

pub fn run(args: &[String]) -> u8 {
    // Editors that support several transports pass the one they picked.
    if let Some(a) = args.iter().find(|a| *a != "--stdio") {
        return usage_error(&format!("unknown option `{a}` of `zex lsp`"));
    }
    // Panic messages can contain parts of the user's source.
    std::panic::set_hook(Box::new(|i| {
        let at = i.location().map(ToString::to_string).unwrap_or_default();
        eprintln!("zex lsp: internal error at {at}");
    }));
    let env = zex_lsp::Env {
        version: VERSION.into(),
        packages: Options {
            offline: true,
            ..Options::from_env()
        },
        stack: STACK_SIZE,
        quiet: zex_lsp::QUIET,
        calm: zex_lsp::CALM,
        slow: zex_lsp::SLOW,
        times: std::env::var_os("ZEX_LSP_TIMES").is_some(),
        stuck: None,
    };
    zex_lsp::serve(BufReader::new(stdin()), stdout(), env)
}
