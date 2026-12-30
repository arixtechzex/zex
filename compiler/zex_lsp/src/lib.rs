//! `zex lsp` (spec §39.7), a Language Server Protocol server. It only reads
//! the open directory and packages that have been fetched before. It doesn't
//! build or start anything and doesn't use the network. The only things it
//! writes, through `zex_pkg`, are in `$ZEX_HOME`: for a project with
//! dependencies it creates missing directories there, and with `vendor = true`
//! it writes `$ZEX_HOME/seen/<hash of the path>` for each package in
//! `vendor/`, a hash that says its files were compared with `zex.lock`. It
//! writes nothing in the project itself.

mod ask;
mod check;
mod complete;
pub mod json;
mod made;
mod names;
mod quick;
mod rename;
pub mod rpc;
mod server;
mod show;
mod tame;
mod text;
pub mod uri;
mod work;

use std::io::{BufRead, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::mpsc::channel;
use std::sync::Arc;
use std::time::Duration;

use rpc::{Message, Queue};

/// How long to wait after the last keystroke before checking the text.
pub const QUIET: Duration = Duration::from_millis(150);

/// How long to wait after the last keystroke before checking the whole program.
/// Until then we only check the edited functions, if that's enough.
pub const CALM: Duration = Duration::from_secs(1);

/// How long a check can take before we tell the editor that it doesn't end.
pub const SLOW: Duration = Duration::from_secs(30);

/// How long the session can take to end once the editor is gone.
pub const LEAVE: Duration = Duration::from_secs(2);

/// The exit code after a bug that the session survived.
pub const PANICKED: u8 = 101;

/// Startup options of the server.
pub struct Env {
    /// The version reported by `initialize`.
    pub version: String,
    /// Where fetched packages are kept. `offline` is always set.
    pub packages: zex_pkg::Options,
    /// Stack size of each thread that parses and checks.
    pub stack: usize,
    /// Normally `QUIET`, `CALM` and `SLOW`. Tests use other values.
    pub quiet: Duration,
    pub calm: Duration,
    pub slow: Duration,
    /// Print to stderr how long the parts of each check take.
    pub times: bool,
    /// Only for tests, always `None` in `zex lsp`. Called with the text of a file
    /// before it's checked, and may never return. We need this because every phase of
    /// the compiler has a limit, so no program causes an endless check.
    pub stuck: Option<fn(&str)>,
}

/// Serves one editor until it sends `exit` or goes away. Returns the exit code.
/// Threads that are blocked or in an endless check can be left behind, so the
/// process has to exit after this.
pub fn serve(
    mut input: impl BufRead + Send + 'static,
    output: impl Write + Send + 'static,
    env: Env,
) -> u8 {
    /// Either the session is over or just the input.
    enum Over {
        Session(u8),
        Input(u8),
    }
    let (tell, over) = channel();
    let queue = Arc::new(Queue::default());
    let q = queue.clone();
    let stack = env.stack;
    let t = tell.clone();
    let reader = std::thread::Builder::new().spawn(move || {
        let mut code = 1;
        loop {
            let m = match rpc::read_frame(&mut input) {
                Ok(Some(body)) => (rpc::read_message(&body), body.len()),
                Ok(None) => break,
                Err(e) => {
                    let fault = (rpc::PARSE_ERROR, e);
                    q.push(Message::Bad(json::Value::Null, fault), 0);
                    break;
                }
            };
            let mut exit = false;
            match &m.0 {
                Message::Request { method, .. } if method == "shutdown" => code = 0,
                Message::Note { method, .. } => exit = method == "exit",
                _ => {}
            }
            q.push(m.0, m.1);
            if exit {
                break;
            }
        }
        q.close();
        let _ = t.send(Over::Input(code));
    });
    let worker = std::thread::Builder::new()
        .stack_size(stack)
        .spawn(move || {
            let run = || server::Server::new(output, env, queue).run();
            let code = catch_unwind(AssertUnwindSafe(run)).unwrap_or(PANICKED);
            let _ = tell.send(Over::Session(code));
        });
    if reader.is_err() || worker.is_err() {
        eprintln!("error: `zex lsp` cannot start a thread");
        return 1;
    }
    match over.recv() {
        Ok(Over::Session(code)) => code,
        Ok(Over::Input(code)) => match over.recv_timeout(LEAVE) {
            Ok(Over::Session(code)) => code,
            // It's formatting something large, or nobody reads its output.
            _ => code,
        },
        Err(_) => PANICKED,
    }
}
