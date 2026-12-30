//! Message framing (a header with the length, then JSON-RPC 2.0), and the queue
//! between the reader and the worker.

use std::collections::VecDeque;
use std::io::{BufRead, Read, Write};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Instant;

use crate::json::{self, map, Value};
use crate::work::Done;

/// Large enough for the largest text, even if every byte is written as `\u0000`.
pub const MAX_MESSAGE: usize = 32 << 20;
const MAX_HEADER: u64 = 8 << 10;

pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;
pub const INTERNAL_ERROR: i64 = -32603;
pub const NOT_INITIALIZED: i64 = -32002;
pub const CANCELLED: i64 = -32800;
pub const CONTENT_MODIFIED: i64 = -32801;
pub const REQUEST_FAILED: i64 = -32803;

/// A code and a message.
pub type Fault = (i64, String);

#[derive(Debug, PartialEq)]
pub enum Message {
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    Note {
        method: String,
        params: Value,
    },
    /// The answer to a request from the server. We don't need any of them.
    Answer,
    /// Something we can't understand. This may have been its id.
    Bad(Value, Fault),
}

/// Reads the bytes of the next message. `None` if the stream ends between two
/// messages. After an error there's no way to tell where the next one starts.
pub fn read_frame(input: &mut impl BufRead) -> Result<Option<Vec<u8>>, String> {
    let mut head = input.by_ref().take(MAX_HEADER);
    let mut length = None;
    let mut first = true;
    loop {
        let mut line = Vec::new();
        let n = head.read_until(b'\n', &mut line);
        if n.map_err(|e| format!("cannot read: {e}"))? == 0 && first {
            return Ok(None);
        }
        first = false;
        let Some(line) = line.strip_suffix(b"\r\n") else {
            return Err("a line of the header does not end, or the header is too long".into());
        };
        if line.is_empty() {
            break;
        }
        let Some(i) = line.iter().position(|b| *b == b':') else {
            return Err("a line of the header has no `:`".into());
        };
        let (name, value) = (line[..i].to_ascii_lowercase(), line[i + 1..].trim_ascii());
        let value = String::from_utf8_lossy(value);
        match &name[..] {
            b"content-length" => {
                let digits = !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit());
                let n = value.parse::<usize>().ok().filter(|_| digits);
                if n.is_none() || length.is_some() {
                    return Err("`Content-Length` is not one number".into());
                }
                length = n;
            }
            // Old clients say `utf8`.
            b"content-type" => {
                let v = value.to_ascii_lowercase();
                let set = v.split_once("charset=").map(|x| x.1.trim_matches('"'));
                if set.is_some_and(|c| c != "utf-8" && c != "utf8") {
                    return Err("only UTF-8 is understood".into());
                }
            }
            _ => {}
        }
    }
    let n = length.ok_or("the header has no `Content-Length`")?;
    if n > MAX_MESSAGE {
        return Err(format!("a message of {n} bytes is too large"));
    }
    let mut body = Vec::new();
    let got = input.by_ref().take(n as u64).read_to_end(&mut body);
    match got {
        Ok(m) if m == n => Ok(Some(body)),
        Ok(_) => Err("the stream ends inside of a message".into()),
        Err(e) => Err(format!("cannot read: {e}")),
    }
}

pub fn write_frame(out: &mut impl Write, v: &Value) -> std::io::Result<()> {
    let body = v.to_string();
    write!(out, "Content-Length: {}\r\n\r\n{body}", body.len())?;
    out.flush()
}

pub fn read_message(body: &[u8]) -> Message {
    let v = match json::parse(body) {
        Ok(v) => v,
        Err(e) => return Message::Bad(Value::Null, (PARSE_ERROR, e)),
    };
    let bad = |id, what: &str| Message::Bad(id, (INVALID_REQUEST, what.into()));
    let Value::Map(mut m) = v else {
        return bad(Value::Null, "a message is an object");
    };
    let id = m.remove("id");
    let good = matches!(id, None | Some(Value::Int(_) | Value::Str(_)));
    let known = id.clone().filter(|_| good).unwrap_or(Value::Null);
    if m.get("jsonrpc") != Some(&"2.0".into()) {
        return bad(known, "`jsonrpc` is not \"2.0\"");
    }
    let method = match m.remove("method") {
        Some(Value::Str(s)) => s,
        None if m.contains_key("result") || m.contains_key("error") => return Message::Answer,
        _ => return bad(known, "`method` is not a string"),
    };
    if !good {
        return bad(known, "`id` is not an integer or a string");
    }
    let params = m.remove("params").unwrap_or(Value::Null);
    if !matches!(params, Value::Null | Value::Map(_) | Value::List(_)) {
        return bad(known, "`params` is not an object or an array");
    }
    match id {
        Some(id) => Message::Request { id, method, params },
        None => Message::Note { method, params },
    }
}

pub fn answer(id: Value, r: Result<Value, Fault>) -> Value {
    let (key, v) = match r {
        Ok(v) => ("result", v),
        Err((code, message)) => {
            let e = map([("code", code.into()), ("message", message.into())]);
            ("error", e)
        }
    };
    map([("jsonrpc", "2.0".into()), ("id", id), (key, v)])
}

pub fn note(method: &str, params: Value) -> Value {
    map([
        ("jsonrpc", "2.0".into()),
        ("method", method.into()),
        ("params", params),
    ])
}

/// Messages that have been read but not processed. Holds as many bytes as the
/// largest message can have, or a single message. When it's full the reader waits.
#[derive(Default)]
pub struct Queue {
    inner: Mutex<Inner>,
    changed: Condvar,
}

#[derive(Default)]
struct Inner {
    list: VecDeque<(Message, usize)>,
    bytes: usize,
    closed: bool,
    /// From the checking threads, with the id of the thread.
    done: VecDeque<(u64, Done)>,
}

pub enum Next {
    Message(Message),
    Done(u64, Done),
    /// The deadline came first.
    Time,
    /// There won't be any more.
    End,
}

impl Queue {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `size` is the length of its text.
    pub fn push(&self, m: Message, size: usize) {
        let mut q = self.lock();
        while !q.list.is_empty() && q.bytes + size > MAX_MESSAGE {
            q = self.changed.wait(q).unwrap_or_else(|e| e.into_inner());
        }
        q.bytes += size;
        q.list.push_back((m, size));
        self.changed.notify_all();
    }

    pub fn done(&self, thread: u64, d: Done) {
        self.lock().done.push_back((thread, d));
        self.changed.notify_all();
    }

    pub fn close(&self) {
        self.lock().closed = true;
        self.changed.notify_all();
    }

    /// The next message. Messages have priority over results, because after an
    /// edit nobody cares about results for the old text. If `until` has passed,
    /// returns whatever is there.
    pub fn pop(&self, until: Option<Instant>) -> Next {
        let mut q = self.lock();
        loop {
            if let Some((m, size)) = q.list.pop_front() {
                q.bytes -= size;
                self.changed.notify_all();
                return Next::Message(m);
            }
            if q.closed {
                return Next::End;
            }
            if let Some((i, d)) = q.done.pop_front() {
                return Next::Done(i, d);
            }
            let Some(t) = until else {
                q = self.changed.wait(q).unwrap_or_else(|e| e.into_inner());
                continue;
            };
            let left = t.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Next::Time;
            }
            let r = self.changed.wait_timeout(q, left);
            q = r.unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    /// Whether `f` is true for one of the waiting messages.
    pub fn any(&self, f: impl Fn(&Message) -> bool) -> bool {
        self.lock().list.iter().any(|(m, _)| f(m))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frames(mut s: &[u8]) -> (Vec<String>, Option<String>) {
        let mut v = Vec::new();
        loop {
            match read_frame(&mut s) {
                Ok(Some(b)) => v.push(String::from_utf8(b).unwrap()),
                Ok(None) => return (v, None),
                Err(e) => return (v, Some(e)),
            }
        }
    }

    #[test]
    fn frames_one_after_the_other() {
        let s = "content-length:2\r\n\r\n{}Content-Type: application/vscode-jsonrpc; charset=utf-8\r\nContent-Length: 4\r\n\r\n\"đ\"";
        assert_eq!(
            frames(s.as_bytes()),
            (vec!["{}".into(), "\"đ\"".into()], None)
        );
        let mut out = Vec::new();
        write_frame(&mut out, &"đ".into()).unwrap();
        assert_eq!(out, "Content-Length: 4\r\n\r\n\"đ\"".as_bytes());
    }

    #[test]
    fn a_header_is_strict() {
        for s in [
            "Content-Length: 2\n\n{}",
            "Content-Length: 2\r\n",
            "Content-Length 2\r\n\r\n{}",
            "Content-Length: -2\r\n\r\n{}",
            "Content-Length: +2\r\n\r\n{}",
            "Content-Length:\r\n\r\n{}",
            "Content-Length: 2 2\r\n\r\n{}",
            "Content-Length: 2\r\nContent-Length: 2\r\n\r\n{}",
            "Content-Length: 99999999999999999999999\r\n\r\n{}",
            "Content-Length: 67108865\r\n\r\n{}",
            "Content-Type: text/plain; charset=latin1\r\nContent-Length: 2\r\n\r\n{}",
            "X: 1\r\n\r\n{}",
            "\r\n",
            "Content-Length: 3\r\n\r\n{}",
            "x",
        ] {
            let (v, e) = frames(s.as_bytes());
            assert!(v.is_empty() && e.is_some(), "{s:?}");
        }
        let long = format!(
            "X: {}\r\nContent-Length: 2\r\n\r\n{{}}",
            "x".repeat(1 << 20)
        );
        assert!(frames(long.as_bytes()).1.unwrap().contains("too long"));
    }

    #[test]
    fn messages_that_are_none() {
        let code = |s: &str| match read_message(s.as_bytes()) {
            Message::Bad(id, (code, _)) => (id, code),
            m => panic!("{s}: {m:?}"),
        };
        let none = Value::Null;
        for (s, want) in [
            ("{", (none.clone(), PARSE_ERROR)),
            ("[]", (none.clone(), INVALID_REQUEST)),
            ("{}", (none.clone(), INVALID_REQUEST)),
            (r#"{"id":1,"method":"x"}"#, (1.into(), INVALID_REQUEST)),
            (
                r#"{"jsonrpc":"1.0","id":1,"method":"x"}"#,
                (1.into(), INVALID_REQUEST),
            ),
            (r#"{"jsonrpc":"2.0","id":1}"#, (1.into(), INVALID_REQUEST)),
            (
                r#"{"jsonrpc":"2.0","id":"a","method":2}"#,
                ("a".into(), INVALID_REQUEST),
            ),
            (
                r#"{"jsonrpc":"2.0","id":1.5,"method":"x"}"#,
                (none.clone(), INVALID_REQUEST),
            ),
            (
                r#"{"jsonrpc":"2.0","id":null,"method":"x"}"#,
                (none, INVALID_REQUEST),
            ),
            (
                r#"{"jsonrpc":"2.0","id":1,"method":"x","params":3}"#,
                (1.into(), INVALID_REQUEST),
            ),
        ] {
            assert_eq!(code(s), want, "{s}");
        }
        let r = r#"{"jsonrpc":"2.0","id":1,"result":null}"#;
        assert_eq!(read_message(r.as_bytes()), Message::Answer);
    }

    #[test]
    fn the_reader_waits_when_too_much_is_there() {
        let q = std::sync::Arc::new(Queue::default());
        let r = q.clone();
        let t = std::thread::spawn(move || {
            for _ in 0..8 {
                r.push(Message::Answer, MAX_MESSAGE / 2 + 1);
            }
            r.close();
        });
        let mut n = 0;
        while let Next::Message(_) = q.pop(None) {
            assert!(q.lock().bytes <= MAX_MESSAGE);
            n += 1;
        }
        t.join().unwrap();
        assert_eq!(n, 8);
        let q = Queue::default();
        assert!(matches!(q.pop(Some(Instant::now())), Next::Time));
    }
}
