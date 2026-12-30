//! A small model of the scheduler of tasks (`runtime/zex_task.c`, `zex_wait.c`), checked in
//! EVERY interleaving. README.md says what it is for, and which step is which function.
//!
//! Each step of a thread is one access that others can see, or one critical section when
//! nothing in it is read without the lock; steps that only touch what a thread owns are
//! joined to the one before. The search visits every state that can be reached and checks:
//!   1. who touches the queues of a worker has it (`state` is ACTIVE with its id);
//!   2. no task runs on two threads, and none is in two queues or twice in one;
//!   3. none of the `zx_fatal("internal error")` of `zex_task.c` can happen;
//!   4. from every state the end of the program can still be reached: no lost wake, no
//!      deadlock, no task left lying.
use std::collections::HashMap;
use std::hash::{Hash, Hasher};

const MW: usize = 3; // workers at most
const ME: usize = 7; // threads at most, the outside one and the watcher among them
const MT: usize = 4; // tasks at most
const MF: usize = 6;
const NO: u8 = 255;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
struct Q {
    n: u8,
    a: [u8; MT],
}
impl Q {
    fn put(&mut self, t: u8) {
        self.a[self.n as usize] = t;
        self.n += 1
    }
    fn put_first(&mut self, t: u8) {
        for i in (0..self.n as usize).rev() {
            self.a[i + 1] = self.a[i]
        }
        self.a[0] = t;
        self.n += 1
    }
    fn take(&mut self) -> u8 {
        let t = self.a[0];
        for i in 1..self.n as usize {
            self.a[i - 1] = self.a[i]
        }
        self.n -= 1;
        self.a[self.n as usize] = 0;
        t
    }
    fn has(&self, t: u8) -> bool {
        self.a[..self.n as usize].contains(&t)
    }
    fn remove(&mut self, t: u8) {
        if let Some(p) = self.a[..self.n as usize].iter().position(|x| *x == t) {
            for i in p + 1..self.n as usize {
                self.a[i - 1] = self.a[i]
            }
            self.n -= 1;
            self.a[self.n as usize] = 0
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
enum How {
    #[default]
    Active,
    InTask,
    Free,
}
/// `state` of a worker: beat, who, how (`ST`).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
struct St {
    beat: u8,
    who: u8,
    how: How,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Wk {
    st: St,
    offered: Option<St>,
    cur: u8,
    live: u8,
    lock: u8,
    inbox: Q,
    back: Q,
    unborn: Q,
    ready: Q,
    asleep: bool,
    seeks: bool,
    held: bool,
    recall: bool,
    poked: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord, Default)]
enum P {
    #[default]
    Nil,
    // the loop of a thread, `loop`
    Loop,
    Bury,
    Inbox,
    Ring,
    Pick,
    Seeks,
    Run,
    HomeLock,
    HomeCount,
    HomePoke, // go_home
    Look,
    Seek,
    StealPut,
    SeekEnd,
    LookLock,
    LookCount,
    LookScan,
    Sleep,
    UpLock,
    UpCount,
    UpSeeks, // look_around, seek, steal
    Help,
    HelpSleepers,
    HelpCas,
    HelpFind,
    HelpLock,
    HelpCount,
    HelpPoke,
    HelpGive,
    HelpAgain, // call_help
    NoMore,
    Scan,      // seeks_no_more, unborn_somewhere
    NewWorker, // start_worker
    Wake,
    WakeBack,
    WakeCount,
    WakePoke, // wake
    SpareMu,
    SpareFirst,
    SparePoke,
    SpareSleep,
    SpareFind,
    SpareOffered,
    SpareTake,
    SpareOver,
    SpareClear, // spare_wait, find_worker
    GoMu,       // let_go
    Watch,
    OfferSet,
    OfferMu,
    NewSpare, // scan, offer, start_spare
    // in a task
    Op,
    In,
    Out,
    Park,
    Parked,
    WaitList,
    WaitOff,
    WaitHow,
    StartLock,
    StartCount,
    StartPut,
    PostTake,
    PostDone,
    StopTake,
    StopDone,
    End,
    Yielded,
    // Mutex and Line of lib/std/sync.zex
    LkTry,
    LkSwap,
    LkAdd,
    LkFree,
    LkFail,
    LkBack,
    LineWake,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
struct F {
    p: P,
    a: u8,
    b: u8,
    s: St,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Stack {
    n: u8,
    f: [F; MF],
}
impl Stack {
    fn new() -> Self {
        Stack {
            n: 0,
            f: [F::default(); MF],
        }
    }
    fn push(&mut self, p: P, a: u8, b: u8) {
        assert!((self.n as usize) < MF, "the model has too few frames");
        self.f[self.n as usize] = F {
            p,
            a,
            b,
            s: St::default(),
        };
        self.n += 1
    }
    fn pop(&mut self) {
        self.n -= 1;
        self.f[self.n as usize] = F::default()
    }
    fn top(&mut self) -> &mut F {
        &mut self.f[self.n as usize - 1]
    }
    fn go(&mut self, p: P, a: u8, b: u8) {
        *self.top() = F {
            p,
            a,
            b,
            s: St::default(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
enum Taken {
    #[default]
    Rests,
    Woken,
    Late,
    Leave,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Tk {
    ip: u8,
    home: u8,
    away: u8,
    woke: bool,
    taken: Taken,
    timer: bool,
    timed: bool,
    listed: bool,
    cancelled: bool,
    shut: bool,
    rl: u8,
    begun: bool,
    done: bool,
    fr: Stack,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Ex {
    made: bool,
    w: u8,
    on: u8,
    homing: u8,
    ended: u8,
    told: bool,
    fr: Stack,
}

/// What tasks wait for: numbers 0.. are of the program, `MV + t` is the end of task t.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
struct Ev {
    n: u8,
    lock: u8,
    q: Q,
}
const MV: usize = 2;

/// `state` of a `Mutex` (0 free, 1 held, 2 held and somebody may wait), and who has it, which only the check knows. Its line is `v[i].q` with
/// the lock of `v[i]`; `v[i].n` is not used for it, as a wake that finds nobody is gone.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Mx {
    is: u8,
    by: u8,
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
struct S {
    w: [Wk; MW],
    wn: u8,
    e: [Ex; ME],
    t: [Tk; MT],
    v: [Ev; MV + MT],
    m: [Mx; MV],
    flags: u8,
    seekers: i8,
    sleepers: i8,
    mu: u8,
    spares: Q8,
    first_asleep: bool,
    made: u8,
}
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
struct Q8 {
    n: u8,
    a: [u8; ME],
}

/// `Give`: zx_task_give_up, the thread is about to stand still and says so once.
/// What a task does. `Spin`: computes until the flag is there, without the runtime.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum O {
    Work,
    Spin(u8),
    Set(u8),
    Spawn(u8),
    Wait(u8),
    WaitT(u8),
    Post(u8),
    Join(u8),
    Cancel(u8),
    Yield,
    Give,
    /// `Mutex.lock`; `LockT`: `lock_timeout`, whose time may come at any moment. Who does not get it goes to the next `Drop`, or ends.
    Lock(u8),
    LockT(u8),
    /// `Mutex.unlock`. After `Drop` it is the `defer` of a lock: it does nothing for who has not got it.
    Unlock(u8),
    /// What comes from here on is in a `drop` or a `defer` (`zx_ctx_hold`): it is also done by who leaves, and is not left.
    Drop,
}
use O::*;

/// Mutants: a step of the code left out or put wrong. The check has to be red for each.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum M {
    None,
    ClearsNew,
    FirstNoOffer,
    OfferNoFirst,
    HeldLeft,
    RecallLeft,
    NoMoreWorkers,
    KeepsRole,
    MailLeavesAll,
    LeftForgets,
    HelpOnce,
    WakeNoLook,
    SleepNoScan,
    OwnWakeNoCas,
    NoWoke,
    BackNoRouse,
    LetGoNoWake,
    RecallNoPoke,
    UnlistLate,
    UnlockNoWake,
    LeaverKeeps,
    TakesWithOne,
    SwapNoLine,
    DropLeaves,
    LockNoPoint,
}

pub struct C {
    pub name: &'static str,
    wmax: u8,
    spares: u8,
    lend: bool,
    first: bool,
    outside: Option<Vec<O>>,
    letgo: bool,
    nofail: bool,
    tasks: Vec<Vec<O>>,
    pub m: M,
}

struct Bad(String);
type R = Result<Vec<(S, String)>, Bad>;

const OUT: usize = ME - 1; // the outside thread: no worker, runs `outside`
const WATCH: usize = ME - 2; // the watcher

fn start(c: &C) -> S {
    let wk = Wk {
        st: St::default(),
        offered: None,
        cur: NO,
        live: 0,
        lock: NO,
        inbox: Q::default(),
        back: Q::default(),
        unborn: Q::default(),
        ready: Q::default(),
        asleep: false,
        seeks: false,
        held: false,
        recall: false,
        poked: false,
    };
    let tk = Tk {
        ip: 0,
        home: NO,
        away: 0,
        woke: false,
        taken: Taken::Rests,
        timer: false,
        timed: false,
        listed: false,
        cancelled: false,
        shut: false,
        rl: NO,
        begun: false,
        done: false,
        fr: Stack::new(),
    };
    let ex = Ex {
        made: false,
        w: NO,
        on: NO,
        homing: NO,
        ended: NO,
        told: false,
        fr: Stack::new(),
    };
    let mut s = S {
        w: [wk; MW],
        wn: 1,
        e: [ex; ME],
        t: [tk; MT],
        v: [Ev {
            n: 0,
            lock: NO,
            q: Q::default(),
        }; MV + MT],
        m: [Mx { is: 0, by: NO }; MV],
        flags: 0,
        seekers: 0,
        sleepers: 0,
        mu: NO,
        spares: Q8::default(),
        first_asleep: false,
        made: 0,
    };
    s.e[0].made = true;
    s.e[0].w = 0;
    s.e[0].fr.push(P::Loop, 0, 0);
    if c.first {
        // begin(): `main` is task 0 and runs on the first thread
        s.w[0].st = St {
            beat: 0,
            who: 0,
            how: How::InTask,
        };
        s.w[0].cur = 0;
        s.e[0].on = 0;
        s.t[0].home = 0;
        s.t[0].begun = true;
        s.t[0].fr.push(P::Op, 0, 0);
    } else {
        // start_worker() of a thread that does not come from a task: it begins as the seeker
        s.w[0].seeks = true;
        s.seekers = 1;
    }
    if c.outside.is_some() {
        s.e[OUT].made = true;
        s.e[OUT].fr.push(P::Op, 0, 0)
    }
    if c.lend {
        s.e[WATCH].made = true;
        s.e[WATCH].fr.push(P::Watch, 0, 0)
    }
    s
}

fn done(c: &C, s: &S) -> bool {
    if c.first {
        return s.t[0].ip as usize >= c.tasks[0].len() && s.e.iter().any(|e| e.on == 0);
    }
    (0..c.tasks.len()).all(|t| s.t[t].done)
}

struct X<'a> {
    c: &'a C,
    s: S,
    e: usize,
    out: Vec<(S, String)>,
}

impl X<'_> {
    /// The frames of what runs on this thread: the task, or the loop.
    fn fr(&mut self) -> &mut Stack {
        let on = self.s.e[self.e].on;
        if on != NO {
            &mut self.s.t[on as usize].fr
        } else {
            &mut self.s.e[self.e].fr
        }
    }
    fn holds(&self, w: u8, what: &str) -> Result<(), Bad> {
        let st = self.s.w[w as usize].st;
        if st.how == How::Active && st.who == self.e as u8 {
            Ok(())
        } else {
            Err(Bad(format!(
                "E{} touches W{w} ({what}) which it has not: {st:?}",
                self.e
            )))
        }
    }
    fn nowhere(&self, t: u8, into: &str) -> Result<(), Bad> {
        for (i, w) in self.s.w.iter().enumerate() {
            for (q, n) in [
                (&w.ready, "ready"),
                (&w.inbox, "inbox"),
                (&w.back, "back"),
                (&w.unborn, "unborn"),
            ] {
                // `next_in`: a task in `ready` that came back from away may be in the inbox as well.
                if q.has(t)
                    && !(into == "inbox" && n != "inbox")
                    && !(n == "inbox" && into != "inbox")
                {
                    return Err(Bad(format!(
                        "task {t} is put into {into} and is in {n} of W{i}"
                    )));
                }
            }
        }
        Ok(())
    }
    /// ready(), ready
    fn ready(&mut self, w: u8, t: u8, first: bool) -> Result<(), Bad> {
        self.holds(w, "ready")?;
        if self.s.t[t as usize].away != 0 {
            if self.c.m != M::NoWoke {
                self.s.t[t as usize].woke = true
            }
            return Ok(());
        }
        self.nowhere(t, "ready")?;
        if self.s.e.iter().any(|e| e.on == t) {
            return Err(Bad(format!("task {t} is made ready and runs")));
        }
        if first {
            self.s.w[w as usize].ready.put_first(t)
        } else {
            self.s.w[w as usize].ready.put(t)
        }
        Ok(())
    }
    /// Task `t` leaves what it does: on to what its `drop`s and `defer`s do.
    fn leave(&mut self, t: u8) {
        let prog = &self.c.tasks[t as usize];
        let ip = self.s.t[t as usize].ip as usize;
        let to = prog[ip..].iter().position(|o| *o == Drop);
        self.s.t[t as usize].ip = to.map_or(prog.len(), |n| ip + n) as u8
    }
    /// why_leave: only what is cancelled leaves here, there is no `with timeout`.
    fn leaves(&self, t: u8) -> bool {
        let t = &self.s.t[t as usize];
        t.cancelled && (!t.shut || self.c.m == M::DropLeaves)
    }
    fn takes(&mut self, v: u8, t: u8) -> Result<(), Bad> {
        let m = &mut self.s.m[v as usize];
        if m.by != NO {
            return Err(Bad(format!("task {t} takes lock {v}, which t{} has", m.by)));
        }
        m.by = t;
        Ok(())
    }
    fn emit(&mut self, l: String) {
        let n = self.s.clone();
        self.out.push((n, l))
    }
    fn new_ex(&mut self) -> Option<usize> {
        (0..WATCH).find(|i| !self.s.e[*i].made)
    }
}

/// All the steps that thread `e` can take from `s`.
fn steps(c: &C, s: &S, e: usize) -> R {
    let mut x = X {
        c,
        s: s.clone(),
        e,
        out: vec![],
    };
    let me = e as u8;
    if !s.e[e].made {
        return Ok(vec![]);
    }
    let on = s.e[e].on;
    let f = *x.fr().top();
    let w = s.e[e].w;
    let wi = w as usize;
    let who = if on != NO {
        format!("E{e} t{on}")
    } else {
        format!("E{e}")
    };
    macro_rules! ok { ($($a:tt)*) => {{ let l = format!("{who} {}", format!($($a)*)); x.emit(l); return Ok(x.out) }} }
    macro_rules! more { ($y:expr, $($a:tt)*) => {{ let l = format!("{who} {}", format!($($a)*)); $y.emit(l); let v = std::mem::take(&mut $y.out); x.out.extend(v); }} }
    macro_rules! blocked {
        () => {
            return Ok(x.out)
        };
    }
    match f.p {
        P::Nil => blocked!(),
        // ------------------------------------------------------------ the loop
        P::Loop => {
            if x.s.e[e].homing != NO {
                x.fr().push(P::HomeLock, 0, 0);
                return steps(c, &x.s, e);
            }
            if w == NO {
                x.fr().push(P::SpareMu, 0, 0);
                return steps(c, &x.s, e);
            }
            x.holds(w, "loop")?;
            if x.s.e[e].ended != NO {
                // bury: zx_job_end wakes who waits (zx_job_end)
                let t = x.s.e[e].ended;
                x.s.e[e].ended = NO;
                x.s.w[wi].live -= 1;
                x.fr().go(P::Bury, t, 0);
                x.fr().push(P::PostTake, MV as u8 + t, 1);
                return steps(c, &x.s, e);
            }
            if x.s.w[wi].held && x.s.w[wi].recall {
                // loop
                x.s.w[wi].held = false;
                x.s.w[wi].recall = false;
                x.s.w[wi].ready.put_first(0);
                x.s.e[e].w = NO;
                x.s.w[wi].st.how = How::Free;
                x.fr().push(P::GoMu, w, 0);
                ok!("lets go of W{w} for main")
            }
            if c.letgo && c.lend && !(c.first && (e == 0 || w == 0)) {
                // loop
                let mut y = X {
                    c,
                    s: x.s.clone(),
                    e,
                    out: vec![],
                };
                y.s.e[e].w = NO;
                y.s.w[wi].st.how = How::Free;
                y.fr().push(P::GoMu, w, 0);
                more!(y, "lets go of W{w}")
            }
            // take_inbox: a look without the lock, then under it
            let k = &x.s.w[wi];
            if k.inbox.n + k.back.n > 0 {
                x.fr().go(P::Inbox, 0, 0)
            } else {
                x.fr().go(P::Ring, 0, 0)
            }
            x.emit(format!("{who} loop W{w}"));
            Ok(x.out)
        }
        P::Bury => {
            x.fr().go(P::Loop, 0, 0);
            steps(c, &x.s, e)
        }
        P::Inbox => {
            if x.s.w[wi].lock != NO {
                blocked!()
            }
            let mut a = x.s.w[wi].inbox;
            let mut b = x.s.w[wi].back;
            x.s.w[wi].inbox = Q::default();
            x.s.w[wi].back = Q::default();
            while a.n > 0 {
                let t = a.take();
                x.ready(w, t, false)?
            }
            while b.n > 0 {
                let t = b.take();
                x.nowhere(t, "ready")?;
                x.s.t[t as usize].away = 2;
                x.s.w[wi].ready.put(t)
            }
            x.fr().go(P::Ring, 0, 0);
            ok!("takes the inbox of W{w}")
        }
        P::Ring => {
            // ring: a time may come at any moment
            for t in 0..c.tasks.len() {
                if x.s.t[t].timer && x.s.t[t].home == w {
                    let mut y = X {
                        c,
                        s: x.s.clone(),
                        e,
                        out: vec![],
                    };
                    y.s.t[t].timer = false;
                    if y.s.t[t].taken == Taken::Rests {
                        y.s.t[t].taken = Taken::Late;
                        y.ready(w, t as u8, false)?
                    }
                    more!(y, "the time of t{t} is over")
                }
            }
            x.fr().go(P::Pick, 0, 0);
            let v = steps(c, &x.s, e)?;
            x.out.extend(v);
            Ok(x.out)
        }
        P::Pick => {
            // loop: in turns, so either may come first
            let k = x.s.w[wi];
            x.holds(w, "pick")?;
            if k.unborn.n > 0 && k.lock == NO {
                let mut y = X {
                    c,
                    s: x.s.clone(),
                    e,
                    out: vec![],
                };
                let t = y.s.w[wi].unborn.take();
                y.fr().go(P::Seeks, t, 0);
                more!(y, "takes t{t}, not begun, of W{w}")
            }
            if k.ready.n > 0 {
                let mut y = X {
                    c,
                    s: x.s.clone(),
                    e,
                    out: vec![],
                };
                let t = y.s.w[wi].ready.take();
                y.fr().go(P::Seeks, t, 0);
                let v = steps(c, &y.s, e)?;
                x.out.extend(v)
            }
            if k.unborn.n == 0 && k.ready.n == 0 {
                x.fr().go(P::Look, 0, 0);
                let v = steps(c, &x.s, e)?;
                x.out.extend(v)
            }
            Ok(x.out)
        }
        P::Seeks => {
            // loop
            x.fr().go(P::Run, f.a, 0);
            if x.s.w[wi].seeks && c.m != M::KeepsRole {
                x.s.w[wi].seeks = false;
                x.fr().push(P::NoMore, 0, 0)
            }
            steps(c, &x.s, e)
        }
        P::Run => {
            // loop
            let t = f.a as usize;
            x.holds(w, "run")?;
            x.fr().go(P::Loop, 0, 0);
            if c.first && t == 0 && e != 0 {
                x.s.w[wi].held = true;
                ok!("puts main aside")
            }
            if x.s.t[t].away == 1 {
                return Err(Bad(format!(
                    "internal error: task {t} that is away was ready"
                )));
            }
            x.s.t[t].away = 0;
            if x.s.t[t].home == NO {
                x.s.t[t].home = w;
                x.s.w[wi].live += 1;
                x.s.t[t].begun = true;
                x.s.t[t].fr.push(P::Op, 0, 0);
                x.s.t[t].fr.push(P::Out, 0, 0)
            }
            if x.s.t[t].fr.n == 0 {
                return Err(Bad(format!("task {t} runs after its end")));
            }
            if x.s.t[t].home != w {
                return Err(Bad(format!("task {t} of W{} runs on W{w}", x.s.t[t].home)));
            }
            if x.s.e.iter().any(|o| o.on == t as u8) {
                return Err(Bad(format!("task {t} runs on two threads")));
            }
            x.s.e[e].on = t as u8;
            ok!("runs t{t}")
        }
        // go_home
        P::HomeLock => {
            let t = x.s.e[e].homing;
            let h = x.s.t[t as usize].home;
            let hi = h as usize;
            if x.s.w[hi].lock != NO {
                blocked!()
            }
            x.s.e[e].homing = NO;
            x.s.e[e].w = NO;
            x.nowhere(t, "back")?;
            x.s.w[hi].back.put(t);
            if x.s.w[hi].asleep && c.m != M::BackNoRouse {
                x.s.w[hi].asleep = false;
                x.s.w[hi].lock = me;
                x.fr().go(P::HomeCount, h, 0)
            } else {
                x.fr().pop()
            }
            ok!("t{t} goes home to W{h}")
        }
        P::HomeCount | P::WakeCount | P::HelpCount => {
            // the second half of rouse, and the unlock
            x.s.sleepers -= 1;
            x.s.w[f.a as usize].lock = NO;
            x.fr().go(
                match f.p {
                    P::HomeCount => P::HomePoke,
                    P::WakeCount => P::WakePoke,
                    _ => P::HelpPoke,
                },
                f.a,
                0,
            );
            ok!("W{} is awake", f.a)
        }
        P::HomePoke | P::WakePoke | P::HelpPoke => {
            x.s.w[f.a as usize].poked = true;
            x.fr().pop();
            ok!("pokes W{}", f.a)
        }
        // ------------------------------------------------------------ nothing to run
        P::Look => {
            // look_around
            x.holds(w, "look_around")?;
            if !x.s.w[wi].seeks {
                x.s.seekers += 1
            }
            x.s.w[wi].seeks = false;
            x.fr().go(P::Seek, 0, 0);
            ok!("W{w} seeks")
        }
        P::Seek => {
            // seek, steal: finds one, or gives up at any time
            for v in 0..x.s.wn as usize {
                if v != wi && x.s.w[v].unborn.n > 0 && x.s.w[v].lock == NO {
                    let mut y = X {
                        c,
                        s: x.s.clone(),
                        e,
                        out: vec![],
                    };
                    let k = y.s.w[v].unborn.n.div_ceil(2);
                    let a = y.s.w[v].unborn.take();
                    let b = if k > 1 { y.s.w[v].unborn.take() } else { NO };
                    y.fr().go(P::StealPut, a, b);
                    more!(y, "steals t{a} of W{v}")
                }
            }
            x.fr().go(P::SeekEnd, 0, 0);
            let v = steps(c, &x.s, e)?;
            x.out.extend(v);
            Ok(x.out)
        }
        P::StealPut => {
            // steal, then seek
            if x.s.w[wi].lock != NO {
                blocked!()
            }
            x.nowhere(f.a, "unborn")?;
            x.s.w[wi].unborn.put(f.a);
            if f.b != NO {
                x.s.w[wi].unborn.put(f.b)
            }
            x.fr().go(P::Loop, 0, 0);
            x.fr().push(P::Help, 1, 0);
            ok!("puts what it stole into W{w}")
        }
        P::SeekEnd => {
            x.s.seekers -= 1;
            x.fr().go(P::LookLock, 0, 0);
            ok!("seeks no longer")
        } // seek
        P::LookLock => {
            // look_around
            if x.s.w[wi].lock != NO {
                blocked!()
            }
            let k = &x.s.w[wi];
            if k.inbox.n + k.back.n + k.unborn.n > 0 || (k.held && k.recall) {
                x.fr().go(P::Loop, 0, 0);
                if c.m != M::MailLeavesAll {
                    x.fr().push(P::Scan, 0, 0)
                }
                ok!("W{w} has mail")
            }
            x.s.w[wi].asleep = true;
            x.s.w[wi].lock = me;
            x.fr().go(P::LookCount, 0, 0);
            ok!("W{w} goes to sleep")
        }
        P::LookCount => {
            x.s.sleepers += 1;
            x.s.w[wi].lock = NO;
            x.fr().go(P::LookScan, 0, 0);
            if c.m == M::SleepNoScan {
                x.fr().go(P::Sleep, 0, 0)
            }
            ok!("W{w} is counted as asleep")
        }
        P::LookScan => {
            // look_around: a worker a step
            let left = f.b | (x.s.w[f.a as usize].unborn.n > 0) as u8;
            let i = f.a;
            if i + 1 < x.s.wn {
                x.fr().go(P::LookScan, i + 1, left)
            } else {
                x.fr().go(P::Sleep, 0, left)
            }
            ok!("W{w} looks at W{i}: left {left}")
        }
        P::Sleep => {
            // zx_poll_wait in look_around: a poke stays until it is read; a moment when something is left, or a timer
            let timer = (0..c.tasks.len()).any(|t| x.s.t[t].timer && x.s.t[t].home == w);
            if x.s.w[wi].poked {
                let mut y = X {
                    c,
                    s: x.s.clone(),
                    e,
                    out: vec![],
                };
                y.s.w[wi].poked = false;
                y.fr().go(P::UpLock, 0, f.b);
                more!(y, "W{w} is poked")
            }
            if f.b != 0 || timer {
                x.fr().go(P::UpLock, 0, f.b);
                more!(x, "W{w} slept long enough")
            }
            Ok(x.out)
        }
        P::UpLock => {
            // look_around
            if x.s.w[wi].lock != NO {
                blocked!()
            }
            if x.s.w[wi].asleep {
                x.s.w[wi].asleep = false;
                x.s.w[wi].lock = me;
                x.fr().go(P::UpCount, 0, f.b)
            } else {
                x.fr().go(P::UpSeeks, 0, f.b)
            }
            ok!("W{w} wakes up")
        }
        P::UpCount => {
            x.s.sleepers -= 1;
            x.s.w[wi].lock = NO;
            x.fr().go(P::UpSeeks, 0, f.b);
            ok!("W{w} is awake")
        }
        P::UpSeeks => {
            // look_around
            x.fr().go(P::Loop, 0, 0);
            if f.b != 0 && !x.s.w[wi].seeks && c.m != M::LeftForgets {
                x.s.w[wi].seeks = true;
                x.s.seekers += 1;
                ok!("W{w} looks again")
            }
            steps(c, &x.s, e)
        }
        // ------------------------------------------------------------ call_help; a: 1 when it gives the role back first
        P::Help => {
            if f.a == 1 {
                x.s.seekers -= 1;
                x.fr().go(P::Help, 0, 0);
                ok!("seeks no longer, calls")
            }
            if x.s.seekers != 0 {
                x.fr().pop();
                ok!("somebody seeks already")
            }
            x.fr().go(P::HelpSleepers, 0, 0);
            ok!("nobody seeks")
        }
        P::HelpSleepers => {
            if x.s.sleepers == 0 {
                if x.s.wn < c.wmax {
                    x.fr().go(P::NewWorker, 0, 0)
                } else {
                    x.fr().pop()
                }
                ok!("nobody sleeps")
            }
            let n = x.s.wn;
            x.fr().go(P::HelpCas, n, 0);
            ok!("somebody sleeps")
        }
        P::HelpCas => {
            if x.s.seekers != 0 {
                x.fr().pop();
                ok!("another calls")
            }
            x.s.seekers = 1;
            x.fr().go(P::HelpFind, 0, f.a);
            ok!("looks for a sleeper")
        }
        P::HelpFind => {
            let (i, n) = (f.a, f.b);
            if i == n {
                x.fr().go(P::HelpGive, 0, 0);
                return steps(c, &x.s, e);
            }
            if x.s.w[i as usize].asleep {
                x.fr().go(P::HelpLock, i, n)
            } else {
                x.fr().go(P::HelpFind, i + 1, n)
            }
            ok!("W{i} asleep: {}", s.w[i as usize].asleep)
        }
        P::HelpLock => {
            let i = f.a as usize;
            if x.s.w[i].lock != NO {
                blocked!()
            }
            if x.s.w[i].asleep {
                x.s.w[i].seeks = true;
                x.s.w[i].asleep = false;
                x.s.w[i].lock = me;
                x.fr().go(P::HelpCount, f.a, 0);
                ok!("W{i} is to seek")
            }
            x.fr().go(P::HelpFind, f.a + 1, f.b);
            ok!("W{i} woke up meanwhile")
        }
        P::HelpGive => {
            x.s.seekers -= 1;
            if c.m == M::HelpOnce {
                x.fr().pop()
            } else {
                x.fr().go(P::HelpAgain, 0, 0)
            }
            ok!("found no sleeper")
        }
        P::HelpAgain => {
            // call_help: a worker a step, then the sleepers
            let i = f.a;
            if i == x.s.wn {
                x.fr().pop();
                ok!("nothing is left")
            }
            if x.s.w[i as usize].unborn.n > 0 {
                if x.s.sleepers != 0
                    || (x.s.wn < c.wmax && x.s.made & 0x80 == 0 && c.m != M::NoMoreWorkers)
                {
                    x.fr().go(P::Help, 0, 0)
                } else {
                    x.fr().pop()
                }
                ok!("W{i} has one, sleepers {}", s.sleepers)
            }
            x.fr().go(P::HelpAgain, i + 1, 0);
            ok!("W{i} has none")
        }
        P::NoMore => {
            x.s.seekers -= 1;
            x.fr().go(P::Scan, 0, 0);
            ok!("W{w} seeks no more")
        }
        P::Scan => {
            // unborn_somewhere, then call_help
            let i = f.a;
            if x.s.w[i as usize].unborn.n > 0 {
                x.fr().go(P::Help, 0, 0);
                ok!("W{i} has one left")
            }
            if i + 1 < x.s.wn {
                x.fr().go(P::Scan, i + 1, 0)
            } else {
                x.fr().pop()
            }
            ok!("W{i} has none left")
        }
        P::NewWorker => {
            // start_worker; when the system gives none: start_worker
            if x.s.wn >= c.wmax {
                x.fr().pop();
                ok!("there are enough workers")
            }
            if !c.nofail {
                let mut y = X {
                    c,
                    s: x.s.clone(),
                    e,
                    out: vec![],
                };
                y.s.seekers += 1;
                y.fr().go(P::NoMore, 0, 0);
                // `workers_max` is what there is from now on: as often as it fails, no new one comes
                y.s.made |= 0x80;
                if s.made & 0x80 == 0 {
                    more!(y, "the system gives no thread")
                }
            }
            if x.s.made & 0x80 != 0 {
                x.fr().pop();
                ok!("there are enough workers")
            }
            let n = x.s.wn as usize;
            let k = x.new_ex().expect("the model has too few threads");
            x.s.e[k].made = true;
            x.s.e[k].w = n as u8;
            x.s.e[k].fr.push(P::Loop, 0, 0);
            x.s.w[n].st = St {
                beat: 0,
                who: k as u8,
                how: How::Active,
            };
            x.s.w[n].seeks = true;
            x.s.seekers += 1;
            x.s.wn += 1;
            x.fr().pop();
            ok!("starts W{n} with E{k}")
        }
        // ------------------------------------------------------------ wake; a: the task
        P::Wake => {
            let t = f.a;
            let h = x.s.t[t as usize].home;
            let k = x.s.w[h as usize].st;
            if w == h && k.who == me && k.how == How::Active {
                x.ready(h, t, false)?;
                x.fr().pop();
                ok!("wakes t{t}, has W{h}")
            }
            if w == h && k.who == me && k.how == How::InTask {
                if c.m != M::OwnWakeNoCas {
                    x.s.w[h as usize].st.how = How::Active
                }
                x.fr().go(P::WakeBack, t, h);
                x.fr().top().s = k;
                ok!("takes W{h} for a moment")
            }
            if x.s.w[h as usize].lock != NO {
                blocked!()
            }
            if x.s.w[h as usize].inbox.has(t) {
                return Err(Bad(format!("task {t} is twice in the inbox")));
            }
            x.s.w[h as usize].inbox.put(t);
            if x.s.w[h as usize].asleep && c.m != M::WakeNoLook {
                x.s.w[h as usize].asleep = false;
                x.s.w[h as usize].lock = me;
                x.fr().go(P::WakeCount, h, 0)
            } else {
                x.fr().pop()
            }
            ok!("t{t} into the inbox of W{h}")
        }
        P::WakeBack => {
            if c.m == M::OwnWakeNoCas {
                x.s.w[f.b as usize].ready.put(f.a)
            } else {
                x.ready(f.b, f.a, false)?
            }
            x.s.w[f.b as usize].st = f.s;
            x.fr().pop();
            ok!("wakes t{}, gives W{} back", f.a, f.b)
        }
        // ------------------------------------------------------------ spare threads
        P::SpareMu => {
            if x.s.mu != NO {
                blocked!()
            }
            x.s.mu = me;
            x.fr().go(
                if c.first && e == 0 {
                    P::SpareFirst
                } else {
                    P::SpareFind
                },
                0,
                0,
            );
            ok!("is spare")
        }
        P::SpareFirst => {
            // find_worker
            let k = &mut x.s.w[0];
            if k.st.how == How::Free && f.a == 0 {
                k.st.how = How::Active;
                k.st.who = 0;
                k.recall = false;
                x.s.e[0].w = 0;
                x.s.mu = NO;
                x.fr().pop();
                ok!("takes W0 for main")
            }
            if let (Some(o), 0) = (k.offered, f.a) {
                if c.m != M::FirstNoOffer {
                    x.fr().go(P::SpareTake, 0, 0);
                    x.fr().top().s = o;
                    ok!("W0 is offered to the first thread")
                }
            }
            let k = &mut x.s.w[0];
            if !k.recall {
                k.recall = true;
                x.fr().go(P::SparePoke, 0, 0);
                ok!("wants W0")
            }
            x.fr().go(P::SpareSleep, 0, 0);
            x.s.first_asleep = true;
            x.s.mu = NO;
            ok!("waits for W0")
        }
        P::SparePoke => {
            if c.m != M::RecallNoPoke {
                x.s.w[0].poked = true
            }
            x.fr().go(P::SpareSleep, 0, 0);
            x.s.first_asleep = true;
            x.s.mu = NO;
            ok!("pokes W0 and waits for it")
        }
        P::SpareFind => {
            // find_worker
            let i = f.a;
            if i == x.s.wn {
                let n = x.s.spares.n as usize;
                x.s.spares.a[n] = me;
                x.s.spares.n += 1;
                x.s.mu = NO;
                x.fr().go(P::SpareSleep, 0, 0);
                ok!("sleeps as a spare one")
            }
            if x.s.w[i as usize].st.how == How::Free && !(i == 0 && c.first) {
                let k = &mut x.s.w[i as usize];
                k.st.how = How::Active;
                k.st.who = me;
                x.s.e[e].w = i;
                x.s.mu = NO;
                x.fr().pop();
                ok!("takes W{i}, which is free")
            }
            x.fr().go(P::SpareOffered, i, 0);
            ok!("W{i} is not free")
        }
        P::SpareOffered => {
            // find_worker
            match x.s.w[f.a as usize].offered {
                None => {
                    x.fr().go(P::SpareFind, f.a + 1, 0);
                    ok!("W{} is not offered", f.a)
                }
                Some(o) => {
                    x.fr().go(P::SpareTake, f.a, 0);
                    x.fr().top().s = o;
                    ok!("W{} is offered", f.a)
                }
            }
        }
        P::SpareTake => {
            // find_worker
            let k = &mut x.s.w[f.a as usize];
            if k.st == f.s {
                k.st.how = How::Active;
                k.st.who = me;
                x.fr().go(P::SpareOver, f.a, 0);
                ok!("takes W{} from its task", f.a)
            }
            let now = x.s.w[f.a as usize].st; // what the failed compare-exchange leaves in its `expected`
            x.fr().go(P::SpareClear, f.a, 0);
            x.fr().top().s = if c.m == M::ClearsNew { now } else { f.s };
            ok!("the task of W{} went on", f.a)
        }
        P::SpareOver => {
            // take_over
            let k = &mut x.s.w[f.a as usize];
            k.offered = None;
            let t = k.cur;
            x.s.t[t as usize].away = 1;
            x.s.e[e].w = f.a;
            x.s.mu = NO;
            x.fr().pop();
            if c.first && e == 0 {
                // who had W0 may have put `main` aside for the first thread, which has W0 itself now
                let k = &mut x.s.w[0];
                if c.m != M::RecallLeft {
                    k.recall = false
                }
                if k.held && c.m != M::HeldLeft {
                    k.held = false;
                    k.ready.put_first(0)
                }
            }
            ok!("t{t} is away")
        }
        P::SpareClear => {
            let k = &mut x.s.w[f.a as usize];
            if k.offered == Some(f.s) {
                k.offered = None
            }
            if c.first && e == 0 {
                x.fr().go(P::SpareFirst, 1, 0)
            } else {
                x.fr().go(P::SpareFind, f.a + 1, 0)
            }
            ok!("the offer of W{} is old", f.a)
        }
        P::SpareSleep => {
            // spare_wait
            if !x.s.e[e].told || x.s.mu != NO {
                blocked!()
            }
            x.s.e[e].told = false;
            x.s.mu = me;
            if c.first && e == 0 {
                x.s.first_asleep = false
            }
            x.fr().go(
                if c.first && e == 0 {
                    P::SpareFirst
                } else {
                    P::SpareFind
                },
                0,
                0,
            );
            ok!("was told")
        }
        P::GoMu => {
            // let_go
            if x.s.mu != NO {
                blocked!()
            }
            x.fr().pop();
            if c.m == M::LetGoNoWake {
                ok!("tells nobody")
            }
            if f.a == 0 && c.first {
                if x.s.first_asleep {
                    x.s.e[0].told = true
                }
            } else {
                wake_spare(&mut x.s);
            }
            ok!("tells who waits for W{}", f.a)
        }
        // ------------------------------------------------------------ the watcher: scan, offer
        P::Watch => {
            for v in 0..x.s.wn as usize {
                let k = x.s.w[v];
                if k.st.how != How::InTask {
                    continue;
                }
                let mut others = k.live as i8 - (!(c.first && k.cur == 0)) as i8;
                if v == 0 && c.first && k.st.who != 0 {
                    others += 1
                }
                if others <= 0 && k.inbox.n + k.back.n == 0 {
                    continue;
                }
                // The same offer once more changes nothing unless somebody can come for it.
                if k.offered == Some(k.st)
                    && !(v == 0 && x.s.first_asleep && !x.s.e[0].told && c.m != M::OfferNoFirst)
                    && x.s.spares.n == 0
                    && x.s.made & 0x7f >= c.spares
                {
                    continue;
                }
                let mut y = X {
                    c,
                    s: x.s.clone(),
                    e,
                    out: vec![],
                };
                y.fr().push(P::OfferSet, v as u8, 0);
                y.fr().top().s = k.st;
                more!(y, "sees W{v} stand still")
            }
            Ok(x.out)
        }
        P::OfferSet => {
            x.s.w[f.a as usize].offered = Some(f.s);
            x.fr().go(P::OfferMu, f.a, 0);
            ok!("offers W{}", f.a)
        }
        P::OfferMu => {
            if x.s.mu != NO {
                blocked!()
            }
            if f.a == 0
                && c.first
                && x.s.first_asleep
                && c.m != M::OfferNoFirst
                && c.m != M::FirstNoOffer
            {
                x.s.e[0].told = true;
                x.fr().pop();
                ok!("tells the first thread")
            }
            if wake_spare(&mut x.s) {
                x.fr().pop()
            } else {
                x.fr().go(P::NewSpare, 0, 0)
            }
            ok!("wakes a spare one: {}", s.spares.n > 0)
        }
        P::NewSpare => {
            x.fr().pop();
            if x.s.made & 0x7f < c.spares {
                let k = x.new_ex().expect("the model has too few threads");
                x.s.made += 1;
                x.s.e[k].made = true;
                x.s.e[k].fr.push(P::Loop, 0, 0);
                ok!("starts the spare E{k}")
            }
            ok!("has no spare one more")
        }
        // ------------------------------------------------------------ in a task
        P::Op => {
            let prog = if e == OUT {
                c.outside.as_ref().unwrap()
            } else {
                &c.tasks[on as usize]
            };
            let ip = if e == OUT { f.a } else { x.s.t[on as usize].ip } as usize;
            if ip >= prog.len() {
                if e == OUT {
                    x.s.e[e].made = false;
                    x.fr().pop();
                    ok!("is over")
                }
                if c.first && on == 0 {
                    blocked!()
                } // `main` is at its end
                x.fr().go(P::End, 0, 0);
                x.fr().push(P::In, 0, 0);
                return steps(c, &x.s, e);
            }
            let next = |x: &mut X| {
                if e == OUT {
                    x.fr().top().a += 1
                } else {
                    x.s.t[on as usize].ip += 1
                }
            };
            match prog[ip] {
                Work => {
                    next(&mut x);
                    ok!("works")
                }
                Spin(k) => {
                    if x.s.flags >> k & 1 == 0 {
                        blocked!()
                    }
                    next(&mut x);
                    ok!("sees flag {k}")
                }
                Set(k) => {
                    x.s.flags |= 1 << k;
                    next(&mut x);
                    ok!("sets flag {k}")
                }
                Spawn(t) => {
                    next(&mut x);
                    let h = if on != NO {
                        x.s.t[on as usize].home
                    } else {
                        let k = prog[..ip].iter().filter(|o| matches!(o, Spawn(_))).count();
                        (k % s.wn as usize) as u8
                    };
                    x.fr().push(P::StartLock, h, t);
                    steps(c, &x.s, e)
                }
                Post(v) => {
                    next(&mut x);
                    x.fr().push(P::PostTake, v, 0);
                    steps(c, &x.s, e)
                }
                Cancel(t) => {
                    next(&mut x);
                    x.fr().push(P::StopTake, t, 0);
                    steps(c, &x.s, e)
                }
                Yield => {
                    next(&mut x);
                    x.fr().push(P::Yielded, 0, 0);
                    x.fr().push(P::In, 0, 0);
                    steps(c, &x.s, e)
                }
                Give => {
                    next(&mut x);
                    let h = x.s.t[on as usize].home;
                    let st = x.s.w[h as usize].st;
                    if st.who == me && st.how == How::InTask {
                        x.fr().push(P::OfferSet, h, 0);
                        x.fr().top().s = st
                    }
                    ok!("is about to stand still")
                }
                Drop => {
                    // only its own: part of the step after it
                    next(&mut x);
                    x.s.t[on as usize].shut = true;
                    steps(c, &x.s, e)
                }
                Lock(v) | LockT(v) => {
                    // job.point; 4: it was told to end before this, and had to leave
                    let told = x.leaves(on);
                    if told && c.m != M::LockNoPoint {
                        x.leave(on);
                        ok!("leaves before it takes lock {v}")
                    }
                    let timed = matches!(prog[ip], LockT(_));
                    x.fr().push(P::LkTry, v, timed as u8 | (told as u8) << 2);
                    ok!("is to take lock {v}")
                }
                Unlock(v) => {
                    let m = &mut x.s.m[v as usize];
                    if m.by != on {
                        if !x.s.t[on as usize].shut {
                            return Err(Bad(format!("task {on} gives back lock {v}, not its own")));
                        }
                        next(&mut x);
                        return steps(c, &x.s, e);
                    }
                    let was = m.is;
                    *m = Mx { is: 0, by: NO };
                    next(&mut x);
                    if was == 2 && c.m != M::UnlockNoWake {
                        x.fr().push(P::LineWake, v, 0)
                    }
                    ok!("gives lock {v} back, it was {was}")
                }
                Wait(_) | WaitT(_) | Join(_) => {
                    // zx_wait_in, under the lock of what it waits for
                    let (v, timed) = match prog[ip] {
                        Wait(v) => (v, false),
                        WaitT(v) => (v, true),
                        Join(t) => (MV as u8 + t, false),
                        _ => unreachable!(),
                    };
                    let q = &mut x.s.v[v as usize];
                    if q.lock != NO {
                        blocked!()
                    }
                    if q.n > 0 {
                        if (v as usize) < MV {
                            q.n -= 1
                        }
                        next(&mut x);
                        ok!("has v{v}")
                    }
                    q.q.put(on);
                    let t = &mut x.s.t[on as usize];
                    t.taken = Taken::Rests;
                    t.timed = timed;
                    x.fr().push(P::WaitList, v, 0);
                    ok!("is to wait for v{v}")
                }
            }
        }
        // Mutex.wait; a: which lock, b: 1 it has a time, 2 the time is over (`more` is false)
        P::LkTry => {
            // compare_swap(0, 1)
            let v = f.a as usize;
            if x.s.m[v].is != 0 {
                x.fr().go(P::LkSwap, f.a, f.b);
                ok!("finds lock {v} taken")
            }
            if f.b & 4 != 0 {
                return Err(Bad(format!("task {on} was told to end and takes lock {v}")));
            }
            x.takes(f.a, on)?;
            x.s.m[v].is = 1;
            x.fr().pop();
            x.s.t[on as usize].ip += 1;
            ok!("has lock {v} at once")
        }
        P::LkSwap => {
            // line.lock and state.swap(2): between the two others can only do what they can do before
            let v = f.a as usize;
            if c.m != M::SwapNoLine {
                if x.s.v[v].lock != NO {
                    blocked!()
                }
                x.s.v[v].lock = me
            }
            let was = x.s.m[v].is;
            x.s.m[v].is = 2;
            if was == 0 {
                x.takes(f.a, on)?;
                if c.m == M::TakesWithOne {
                    x.s.m[v].is = 1
                }
                x.fr().go(P::LkFree, f.a, f.b)
            } else if f.b & 2 != 0 {
                x.fr().go(P::LkFail, f.a, f.b)
            } else {
                x.fr().go(P::LkAdd, f.a, f.b)
            }
            ok!("sets lock {v} to 2, it was {was}")
        }
        P::LkFree | P::LkFail => {
            // line.unlock
            if c.m != M::SwapNoLine {
                x.s.v[f.a as usize].lock = NO
            }
            x.fr().pop();
            if f.p == P::LkFail {
                x.leave(on);
                ok!("gives up lock {}", f.a)
            }
            x.s.t[on as usize].ip += 1;
            ok!("has lock {}", f.a)
        }
        P::LkAdd => {
            // Line.rest: zx_wait_sleep, zx_wait_in
            let q = &mut x.s.v[f.a as usize];
            if c.m == M::SwapNoLine && q.lock != NO {
                blocked!()
            }
            q.q.put(on);
            q.lock = NO;
            let t = &mut x.s.t[on as usize];
            t.taken = Taken::Rests;
            t.timed = f.b & 1 != 0;
            x.fr().go(P::LkBack, f.a, f.b);
            x.fr().push(P::WaitList, f.a, 0);
            ok!("is in the line of lock {}", f.a)
        }
        P::LkBack => {
            // Line.rest: zx_wait_leaves
            if x.leaves(on) {
                x.fr().pop();
                x.leave(on);
                if c.m != M::LeaverKeeps {
                    x.fr().push(P::LineWake, f.a, 0)
                }
                ok!("leaves lock {}", f.a)
            }
            x.fr().go(P::LkSwap, f.a, f.b);
            ok!("tries lock {} again", f.a)
        }
        P::LineWake => {
            // Line.wake: zx_wait_wake(1), zx_wait_claim
            let v = f.a as usize;
            if x.s.v[v].lock != NO {
                blocked!()
            }
            while x.s.v[v].q.n > 0 {
                let t = x.s.v[v].q.take();
                if x.s.t[t as usize].taken == Taken::Rests {
                    x.s.t[t as usize].taken = Taken::Woken;
                    x.s.v[v].lock = me;
                    x.fr().go(P::PostDone, f.a, 0);
                    x.fr().push(P::Wake, t, 0);
                    ok!("claims t{t} for lock {v}")
                }
            }
            x.fr().pop();
            ok!("finds nobody in the line of lock {v}")
        }
        P::WaitList => {
            // zx_rest_here
            let shut = x.s.t[on as usize].shut && c.m != M::DropLeaves;
            let t = &mut x.s.t[on as usize];
            if shut {
                // not listed: nobody can take it but who wakes it
                x.fr().go(P::WaitHow, f.a, 0);
                x.fr().push(P::Park, 0, 0);
                x.fr().push(P::In, 0, 0);
                return steps(c, &x.s, e);
            }
            if t.rl != NO {
                blocked!()
            }
            if t.cancelled {
                if t.taken == Taken::Rests {
                    t.taken = Taken::Leave;
                    x.fr().go(P::WaitHow, f.a, 0);
                    ok!("has to leave")
                }
                x.fr().go(P::WaitHow, f.a, 0) // somebody woke it, and that has to arrive
            } else {
                t.listed = true;
                x.fr().go(P::WaitOff, f.a, 0)
            }
            x.fr().push(P::Park, 0, 0);
            x.fr().push(P::In, 0, 0);
            ok!("says where it rests")
        }
        P::Park => {
            // park, the task has its worker
            let h = x.s.t[on as usize].home;
            x.holds(h, "park")?;
            let t = &mut x.s.t[on as usize];
            if t.woke {
                t.woke = false;
                x.fr().go(P::Out, 0, 0);
                return steps(c, &x.s, e);
            }
            if t.timed {
                t.timer = true
            }
            x.fr().go(P::Parked, 0, 0);
            x.s.e[e].on = NO;
            ok!("rests")
        }
        P::Parked => {
            let h = x.s.t[on as usize].home;
            x.holds(h, "parked")?;
            x.s.t[on as usize].timer = false;
            x.fr().go(P::Out, 0, 0);
            steps(c, &x.s, e)
        }
        P::WaitOff => {
            let t = &mut x.s.t[on as usize];
            if t.rl != NO {
                blocked!()
            }
            t.listed = false;
            x.fr().go(P::WaitHow, f.a, 0);
            ok!("is off the list")
        } // zx_rest_here
        P::WaitHow => {
            // zx_rest_here, zx_wait_in
            let how = x.s.t[on as usize].taken;
            match how {
                Taken::Rests => return Err(Bad(format!("task {on} goes on and nobody woke it"))),
                Taken::Woken => {}
                _ => {
                    let q = &mut x.s.v[f.a as usize];
                    if q.lock != NO {
                        blocked!()
                    }
                    if c.m != M::UnlistLate {
                        q.q.remove(on)
                    }
                }
            }
            let t = &mut x.s.t[on as usize];
            t.taken = Taken::Rests;
            t.timed = false;
            x.fr().pop();
            if x.fr().top().p == P::LkBack {
                if how == Taken::Late {
                    x.fr().top().b |= 2
                }
            } else if how == Taken::Leave {
                x.leave(on)
            } else {
                x.s.t[on as usize].ip += 1
            }
            ok!("goes on: {how:?}")
        }
        P::In => {
            // in. The load of the beat and the CAS are one step: with `who` this thread the beat only changes here.
            let h = x.s.t[on as usize].home;
            let k = &mut x.s.w[h as usize];
            x.s.t[on as usize].fr.pop();
            if k.st.who == me && k.st.how == How::InTask {
                k.st.how = How::Active;
                ok!("has W{h}")
            }
            x.s.e[e].homing = on;
            x.s.e[e].on = NO;
            ok!("lost W{h}")
        }
        P::Out => {
            let h = x.s.t[on as usize].home;
            x.holds(h, "out")?;
            let k = &mut x.s.w[h as usize];
            k.cur = on;
            k.st.beat += 1;
            k.st.how = How::InTask;
            x.fr().pop();
            ok!("goes on in W{h}")
        } // out
        P::Yielded => {
            // zx_task_yield
            let h = x.s.t[on as usize].home;
            x.holds(h, "yield")?;
            if x.s.t[on as usize].woke {
                return Err(Bad(format!(
                    "internal error: task {on} that does not rest was made ready"
                )));
            }
            x.fr().go(P::Out, 0, 0);
            x.s.e[e].on = NO;
            x.nowhere(on, "ready")?;
            x.s.w[h as usize].ready.put(on);
            ok!("lets others go first")
        }
        P::End => {
            // zx_task_begin
            let h = x.s.t[on as usize].home;
            x.holds(h, "end")?;
            if x.s.t[on as usize].woke {
                return Err(Bad(format!(
                    "internal error: task {on} that ends was made ready"
                )));
            }
            if let Some(v) = x.s.m.iter().position(|m| m.by == on) {
                return Err(Bad(format!("task {on} ends and has lock {v}")));
            }
            x.fr().pop();
            x.s.e[e].ended = on;
            x.s.e[e].on = NO;
            ok!("ends")
        }
        // zx_task_start; a: the worker, b: the task
        P::StartLock => {
            let k = &mut x.s.w[f.a as usize];
            if k.lock != NO {
                blocked!()
            }
            if k.asleep {
                k.asleep = false;
                k.lock = me;
                x.fr().go(P::StartCount, f.a, f.b);
                ok!("starts t{}, W{} sleeps", f.b, f.a)
            }
            x.nowhere(f.b, "unborn")?;
            x.s.w[f.a as usize].unborn.put(f.b);
            x.fr().go(P::Help, 0, 0);
            ok!("t{} into W{}", f.b, f.a)
        }
        P::StartCount => {
            x.s.sleepers -= 1;
            x.fr().go(P::StartPut, f.a, f.b);
            ok!("W{} is awake", f.a)
        }
        P::StartPut => {
            x.nowhere(f.b, "unborn")?;
            x.s.w[f.a as usize].unborn.put(f.b);
            x.s.w[f.a as usize].lock = NO;
            x.fr().go(P::HelpPoke, f.a, 0);
            ok!("t{} into W{}", f.b, f.a)
        }
        // zx_wait_tell, zx_wait_claim; a: what for, b: 1 for the end of a job
        P::PostTake => {
            let v = f.a as usize;
            if x.s.v[v].lock != NO {
                blocked!()
            }
            while x.s.v[v].q.n > 0 {
                let t = x.s.v[v].q.take();
                if x.s.t[t as usize].taken == Taken::Rests {
                    x.s.t[t as usize].taken = Taken::Woken;
                    x.s.v[v].lock = me;
                    if f.b == 1 {
                        x.s.v[v].n = 1;
                        x.s.t[v - MV].done = true
                    }
                    x.fr().go(P::PostDone, f.a, f.b);
                    x.fr().push(P::Wake, t, 0);
                    ok!("claims t{t} for v{v}")
                }
            }
            x.s.v[v].n += 1;
            if f.b == 1 {
                x.s.v[v].n = 1;
                x.s.t[v - MV].done = true
            }
            x.fr().pop();
            ok!("v{v} is there")
        }
        P::PostDone => {
            let v = f.a as usize;
            x.s.v[v].lock = NO;
            if f.b == 1 && x.s.v[v].q.n > 0 {
                x.fr().go(P::PostTake, f.a, f.b)
            } else {
                x.fr().pop()
            }
            ok!("v{v} is told")
        }
        // zx_job_stop
        P::StopTake => {
            let t = f.a as usize;
            if x.s.t[t].rl != NO {
                blocked!()
            }
            x.s.t[t].cancelled = true;
            if x.s.t[t].listed && x.s.t[t].taken == Taken::Rests {
                x.s.t[t].taken = Taken::Leave;
                x.s.t[t].rl = me;
                x.fr().go(P::StopDone, f.a, 0);
                x.fr().push(P::Wake, f.a, 0)
            } else {
                x.fr().pop()
            }
            ok!("cancels t{t}")
        }
        P::StopDone => {
            x.s.t[f.a as usize].rl = NO;
            x.fr().pop();
            ok!("t{} is told to leave", f.a)
        }
    }
}

fn wake_spare(s: &mut S) -> bool {
    // wake_spare
    if s.spares.n == 0 {
        return false;
    }
    s.spares.n -= 1;
    let k = s.spares.a[s.spares.n as usize];
    s.spares.a[s.spares.n as usize] = 0;
    s.e[k as usize].told = true;
    true
}

/// Two sums in one pass; `derive(Hash)` gives it byte by byte.
struct H2(u64, u64);
impl Hasher for H2 {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, b: &[u8]) {
        for c in b.chunks(8) {
            let mut w = [0u8; 8];
            w[..c.len()].copy_from_slice(c);
            self.write_u64(u64::from_le_bytes(w))
        }
    }
    fn write_u8(&mut self, i: u8) {
        self.write_u64(i as u64)
    }
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x517c_c1b7_2722_0a95);
        self.1 = (self.1 ^ i.wrapping_add(0x9E37_79B9))
            .wrapping_mul(0x0000_0100_0000_01B3)
            .rotate_left(23);
    }
}
fn finger(s: &S) -> u64 {
    let mut h = H2(1, 0xcbf2_9ce4_8422_2325);
    s.hash(&mut h);
    let x = (h.0 ^ h.1.rotate_left(32)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x ^ x >> 29
}

/// What the search says: how many states and steps, or what is wrong and how it came to it.
pub fn check(c: &C, most: usize) -> Result<(usize, usize), (usize, String, Vec<String>)> {
    let s0 = start(c);
    let mut seen: HashMap<u64, u32> = HashMap::new();
    seen.insert(finger(&s0), 0);
    let mut parent: Vec<(u32, u8)> = vec![(0, 0)];
    let mut edges: Vec<u32> = vec![];
    let mut first: Vec<u32> = vec![0];
    let mut goal: Vec<u32> = vec![];
    // States are looked at in the order of their numbers: `first[i]..first[i + 1]` are the steps from state i.
    let mut now = vec![(0u32, s0.clone())];
    let mut next = vec![];
    // The way to a state: the numbers of the steps, done once more from the start.
    let way = |parent: &[(u32, u8)], mut i: u32, last: Option<String>| -> Vec<String> {
        let mut k = vec![];
        while i != 0 {
            k.push(parent[i as usize].1);
            i = parent[i as usize].0
        }
        k.reverse();
        let mut s = start(c);
        let mut out = vec![];
        for n in k {
            let all: Vec<_> = (0..ME)
                .flat_map(|e| steps(c, &s, e).unwrap_or_default())
                .collect();
            let (t, l) = all[n as usize].clone();
            out.push(l);
            s = t
        }
        if let Some(l) = last {
            out.push(l)
        } else {
            out.push(format!(
                "then: seekers {} sleepers {} spare {}",
                s.seekers, s.sleepers, s.spares.n
            ));
            for (i, w) in s.w.iter().enumerate().take(s.wn as usize) {
                out.push(format!("  W{i} {:?} E{} asleep {} seeks {} ready {:?} inbox {:?} back {:?} unborn {:?} held {} recall {}", w.st.how, w.st.who, w.asleep, w.seeks, &w.ready.a[..w.ready.n as usize], &w.inbox.a[..w.inbox.n as usize], &w.back.a[..w.back.n as usize], &w.unborn.a[..w.unborn.n as usize], w.held, w.recall))
            }
            for e in 0..ME {
                if s.e[e].made {
                    let on = s.e[e].on;
                    let f = if on != NO {
                        s.t[on as usize].fr
                    } else {
                        s.e[e].fr
                    };
                    out.push(format!(
                        "  E{e} on {} at {:?}",
                        if on == NO {
                            "its loop".into()
                        } else {
                            format!("t{on}")
                        },
                        f.f[..f.n as usize].iter().map(|f| f.p).collect::<Vec<_>>()
                    ))
                }
            }
        }
        out
    };
    while !now.is_empty() {
        for (i, s) in now.drain(..) {
            if done(c, &s) {
                goal.push(i);
                first.push(edges.len() as u32);
                continue;
            }
            let mut k = 0u8;
            for e in 0..ME {
                let v = match steps(c, &s, e) {
                    Ok(v) => v,
                    Err(Bad(m)) => {
                        return Err((
                            parent.len(),
                            m.clone(),
                            way(&parent, i, Some(format!("E{e}: {m}"))),
                        ));
                    }
                };
                for (t, _) in v {
                    let h = finger(&t);
                    let n = parent.len() as u32;
                    let j = *seen.entry(h).or_insert(n);
                    if j == n {
                        parent.push((i, k));
                        next.push((n, t.clone()))
                    }
                    edges.push(j);
                    k += 1;
                }
            }
            first.push(edges.len() as u32);
            if parent.len() > most {
                return Err((
                    parent.len(),
                    "TOO LARGE: not checked to the end".into(),
                    vec![],
                ));
            }
        }
        std::mem::swap(&mut now, &mut next);
    }
    // From which states can the end be reached: backwards from it.
    let n = parent.len();
    let m = edges.len();
    let mut at = vec![0u32; n + 1];
    drop(seen);
    for j in &edges {
        at[*j as usize + 1] += 1
    }
    for i in 0..n {
        at[i + 1] += at[i]
    }
    let mut from = vec![0u32; m];
    let mut fill = at.clone();
    for i in 0..n {
        for k in first[i]..first[i + 1] {
            let j = edges[k as usize] as usize;
            from[fill[j] as usize] = i as u32;
            fill[j] += 1
        }
    }
    let mut can = vec![false; n];
    for g in &goal {
        can[*g as usize] = true
    }
    let mut todo = goal;
    while let Some(j) = todo.pop() {
        for k in at[j as usize]..at[j as usize + 1] {
            let i = from[k as usize];
            if !can[i as usize] {
                can[i as usize] = true;
                todo.push(i)
            }
        }
    }
    match can.iter().position(|x| !x) {
        None => Ok((n, m)),
        Some(i) => Err((
            n,
            "from here the program never ends".into(),
            way(&parent, i as u32, None),
        )),
    }
}

/// Every program ends when tasks simply run one after the other in any order: else a scenario would be red for itself.
pub fn scenarios() -> Vec<C> {
    let c = |name, wmax, spares, lend, first, outside: Option<Vec<O>>, letgo, tasks| C {
        name,
        wmax,
        spares,
        lend,
        first,
        outside,
        letgo,
        nofail: true,
        tasks,
        m: M::None,
    };
    let mut v = vec![
        // tasks that need each other and compute: without lending every one needs a worker of its own
        c(
            "help-outside",
            2,
            0,
            false,
            false,
            Some(vec![Spawn(0), Spawn(1)]),
            false,
            vec![vec![Spin(0)], vec![Set(0)]],
        ),
        c(
            "help-main",
            2,
            0,
            false,
            true,
            None,
            false,
            vec![vec![Spawn(1), Spin(0)], vec![Set(0)]],
        ),
        c(
            "help-main-3",
            3,
            0,
            false,
            true,
            None,
            false,
            vec![
                vec![Spawn(1), Spawn(2), Spin(0)],
                vec![Spin(1), Set(0)],
                vec![Set(1)],
            ],
        ),
        c(
            "help-chain",
            3,
            0,
            false,
            true,
            None,
            false,
            vec![
                vec![Spawn(1), Spin(0)],
                vec![Spawn(2), Spin(1), Set(0)],
                vec![Set(1)],
            ],
        ),
        c(
            "help-mail",
            3,
            0,
            false,
            true,
            None,
            false,
            vec![
                vec![Spawn(1), Spawn(2), Spin(0)],
                vec![Wait(0), Spin(1), Set(0)],
                vec![Post(0), Spawn(3)],
                vec![Set(1)],
            ],
        ),
        c(
            "help-left",
            3,
            0,
            false,
            true,
            None,
            false,
            vec![
                vec![Spawn(1), Spawn(2), Post(0), Spin(0)],
                vec![Wait(0), Spin(1), Set(0)],
                vec![Set(1)],
            ],
        ),
        // waits, wakes, times, cancels; one worker and two
        c(
            "wake-1",
            1,
            0,
            false,
            true,
            None,
            false,
            vec![
                vec![Spawn(1), Spawn(2), Join(1), Join(2)],
                vec![Wait(0)],
                vec![Post(0)],
            ],
        ),
        c(
            "wake-2",
            2,
            0,
            false,
            true,
            None,
            false,
            vec![
                vec![Spawn(1), Spawn(2), Join(1), Join(2)],
                vec![Wait(0)],
                vec![Post(0)],
            ],
        ),
        c(
            "time-2",
            2,
            0,
            false,
            true,
            None,
            false,
            vec![vec![Spawn(1), Join(1)], vec![WaitT(0), WaitT(1)]],
        ),
        c(
            "time-wake-2",
            2,
            0,
            false,
            true,
            None,
            false,
            vec![vec![Spawn(1), Post(0), Join(1)], vec![WaitT(0)]],
        ),
        c(
            "cancel-2",
            2,
            0,
            false,
            true,
            None,
            false,
            vec![vec![Spawn(1), Cancel(1), Join(1)], vec![Wait(0)]],
        ),
        c(
            "cancel-time-wake-2",
            2,
            0,
            false,
            true,
            None,
            false,
            vec![
                vec![Spawn(1), Post(0), Cancel(1), Join(1)],
                vec![WaitT(0), Wait(1)],
            ],
        ),
        c(
            "outside-wakes",
            2,
            0,
            false,
            false,
            Some(vec![Spawn(0), Post(0), Post(1)]),
            false,
            vec![vec![Wait(0), Wait(1)]],
        ),
        // lending
        c(
            "lend-main",
            2,
            2,
            true,
            true,
            None,
            false,
            vec![vec![Spawn(1), Join(1), Spin(0)], vec![Set(0)]],
        ),
        c(
            "lend-one-worker-each",
            1,
            1,
            true,
            false,
            Some(vec![Spawn(0), Spawn(1)]),
            false,
            vec![vec![Wait(0), Spin(0)], vec![Post(0), Wait(1), Set(0)]]
                .into_iter()
                .enumerate()
                .map(|(i, mut t): (usize, Vec<O>)| {
                    if i == 1 {
                        t = vec![Yield, Post(0), Yield, Set(0)]
                    }
                    t
                })
                .collect(),
        ),
        c(
            "lend-wake-away",
            1,
            1,
            true,
            false,
            Some(vec![Spawn(0), Spawn(1)]),
            false,
            vec![vec![Yield, Work, Wait(0)], vec![Yield, Post(0)]],
        ),
        c(
            "lend-time-away",
            1,
            1,
            true,
            false,
            Some(vec![Spawn(0), Spawn(1)]),
            false,
            vec![vec![Yield, WaitT(0)], vec![Yield, Work, Yield]],
        ),
        c(
            "lend-cancel-away",
            1,
            1,
            true,
            false,
            Some(vec![Spawn(0), Spawn(1)]),
            false,
            vec![vec![Yield, Work, Wait(0)], vec![Yield, Cancel(0)]],
        ),
        c(
            "recall",
            1,
            1,
            true,
            true,
            None,
            false,
            vec![
                vec![Spawn(1), Yield, Work, Join(1)],
                vec![Yield, Work, Yield],
            ],
        ),
        // Two workers and two spare threads, as the runtime has them. `t1` has begun before `main` computes: one that has not makes no thread start.
        c(
            "lend-two-workers",
            2,
            2,
            true,
            true,
            None,
            false,
            vec![
                vec![Spawn(1), Wait(0), Spin(0)],
                vec![Post(0), Yield, Set(0)],
            ],
        ),
        // t1 has begun: for one that has not, no thread more is started (spec §32.1), and `main` would wait for it for good.
        c(
            "recall-spin",
            1,
            1,
            true,
            true,
            None,
            false,
            vec![
                vec![Spawn(1), Wait(0), Spin(0), Join(1)],
                vec![Post(0), Yield, Set(0), Yield],
            ],
        ),
        // t1 is on the first thread and t2 on the spare one, always; then the first thread is idle, and t2 computes until `main` goes on
        c(
            "first-idle",
            1,
            1,
            true,
            true,
            None,
            false,
            vec![
                vec![Spawn(2), Wait(0), Set(0), Join(2)],
                vec![Post(1), Spin(1), Post(0)],
                vec![Spawn(1), Wait(1), Set(1), Spin(0)],
            ],
        ),
        c(
            "first-again",
            1,
            1,
            true,
            true,
            None,
            false,
            vec![
                vec![Spawn(2), Wait(0), Set(0), Yield, Yield, Join(1), Join(2)],
                vec![Post(1), Spin(1), Post(0), Yield, Spin(2)],
                vec![Spawn(1), Wait(1), Set(1), Spin(0), Yield, Set(2)],
            ],
        ),
        // no watcher (one worker): each offer is made once
        c(
            "give-up",
            1,
            1,
            false,
            false,
            Some(vec![Spawn(0), Spawn(1)]),
            false,
            vec![
                vec![Give, Post(0), Yield, Give, Spin(0)],
                vec![Wait(0), Set(0)],
            ],
        ),
        c(
            "give-up-main",
            1,
            1,
            false,
            true,
            None,
            false,
            vec![
                vec![Spawn(1), Give, Spin(1), Give, Spin(0), Join(1)],
                vec![Set(1), Yield, Set(0)],
            ],
        ),
        c(
            "let-go",
            1,
            1,
            true,
            false,
            Some(vec![Spawn(0), Post(0)]),
            true,
            vec![vec![Wait(0), Work]],
        ),
    ];
    // Mutex, with lock 0 unless `v0` is something else there
    let give = || vec![Lock(0), Yield, Unlock(0)];
    v.extend([
        c(
            "lock-2",
            2,
            0,
            false,
            true,
            None,
            false,
            vec![vec![Spawn(1), Spawn(2), Join(1), Join(2)], give(), give()],
        ),
        c(
            "lock-3-1",
            1,
            0,
            false,
            true,
            None,
            false,
            vec![
                vec![Spawn(1), Spawn(2), Spawn(3), Join(1), Join(2), Join(3)],
                give(),
                give(),
                give(),
            ],
        ),
        c(
            "lock-main",
            2,
            0,
            false,
            true,
            None,
            false,
            vec![
                vec![
                    Spawn(1),
                    Spawn(2),
                    Lock(0),
                    Yield,
                    Unlock(0),
                    Join(1),
                    Join(2),
                ],
                give(),
                give(),
            ],
        ),
        c(
            "lock-cancel-1",
            1,
            0,
            false,
            true,
            None,
            false,
            vec![
                vec![
                    Spawn(1),
                    Spawn(2),
                    Lock(0),
                    Yield,
                    Unlock(0),
                    Cancel(1),
                    Join(1),
                    Join(2),
                ],
                give(),
                give(),
            ],
        ),
        c(
            "lock-cancel",
            2,
            0,
            false,
            true,
            None,
            false,
            vec![
                vec![
                    Spawn(1),
                    Spawn(2),
                    Lock(0),
                    Yield,
                    Unlock(0),
                    Cancel(1),
                    Join(1),
                    Join(2),
                ],
                give(),
                give(),
            ],
        ),
        c(
            "lock-cancel-both",
            2,
            0,
            false,
            true,
            None,
            false,
            vec![
                vec![
                    Spawn(1),
                    Spawn(2),
                    Lock(0),
                    Unlock(0),
                    Cancel(1),
                    Cancel(2),
                    Join(1),
                    Join(2),
                ],
                vec![Lock(0), Unlock(0), Drop, Lock(0), Unlock(0)],
                give(),
            ],
        ),
        c(
            "lock-drop",
            2,
            0,
            false,
            true,
            None,
            false,
            // `main` waits for what the end of the `drop` says: it has to get there.
            vec![
                vec![
                    Spawn(1),
                    Cancel(1),
                    Lock(0),
                    Yield,
                    Unlock(0),
                    Wait(0),
                    Join(1),
                ],
                vec![
                    Lock(0),
                    Wait(1),
                    Drop,
                    Unlock(0),
                    Lock(0),
                    Unlock(0),
                    Post(0),
                ],
            ],
        ),
        c(
            "lock-time",
            2,
            0,
            false,
            true,
            None,
            false,
            vec![
                vec![
                    Spawn(1),
                    Spawn(2),
                    Lock(0),
                    Yield,
                    Unlock(0),
                    Join(1),
                    Join(2),
                ],
                vec![LockT(0), Yield, Drop, Unlock(0)],
                give(),
            ],
        ),
        c(
            "lock-time-cancel",
            2,
            0,
            false,
            true,
            None,
            false,
            vec![
                vec![
                    Spawn(1),
                    Spawn(2),
                    Lock(0),
                    Unlock(0),
                    Cancel(1),
                    Join(1),
                    Join(2),
                ],
                vec![LockT(0), Drop, Unlock(0)],
                give(),
            ],
        ),
        c(
            "lock-lend",
            1,
            1,
            true,
            true,
            None,
            false,
            vec![
                vec![Spawn(1), Wait(1), Lock(0), Spin(0), Unlock(0), Join(1)],
                vec![Post(1), Yield, Set(0), Lock(0), Unlock(0)],
            ],
        ),
    ]);
    let mut f = c(
        "no-thread",
        2,
        0,
        false,
        false,
        Some(vec![Spawn(0), Spawn(1)]),
        false,
        vec![vec![Work], vec![Work]],
    );
    f.nofail = false;
    v.push(f);
    v
}

pub fn mutants() -> Vec<(M, &'static str, &'static str)> {
    vec![
        (
            M::KeepsRole,
            "help-outside",
            "before 2b3530b0: who was called keeps the role while it has tasks of its own",
        ),
        (
            M::MailLeavesAll,
            "help-outside",
            "before 85de26f6: mail ends the search and nobody is called",
        ),
        (
            M::LeftForgets,
            "help-left",
            "before 85de26f6: it slept a moment only, was woken for something else and forgot",
        ),
        (
            M::HelpOnce,
            "help-main-3",
            "before 85de26f6: call_help finds all awake and does not look again",
        ),
        (
            M::FirstNoOffer,
            "first-idle",
            "before b42fefd0: the first thread takes W0 only when it is free, not when it is offered",
        ),
        (
            M::OfferNoFirst,
            "first-idle",
            "the offer does not tell the first thread, which sleeps",
        ),
        (
            M::HeldLeft,
            "recall",
            "the first thread takes the offer and leaves `main` put aside",
        ),
        (
            M::RecallLeft,
            "first-again",
            "the first thread takes the offer and still asks for W0",
        ),
        (
            M::ClearsNew,
            "give-up",
            "before 5e363ac5: who comes too late for an offer clears the next one, not the old one",
        ),
        (
            M::NoMoreWorkers,
            "help-main-3",
            "before 7ee08ba9: call_help finds all awake, more workers may be started, and it starts none",
        ),
        (
            M::SleepNoScan,
            "help-main",
            "goes to sleep without a look at what is there",
        ),
        (
            M::WakeNoLook,
            "wake-2",
            "wake does not look whether the worker sleeps",
        ),
        (
            M::OwnWakeNoCas,
            "lend-wake-away",
            "wake from a task without taking the worker",
        ),
        (
            M::NoWoke,
            "lend-wake-away",
            "a wake for a task that is away is dropped",
        ),
        (
            M::BackNoRouse,
            "lend-one-worker-each",
            "a task that comes home does not wake the worker",
        ),
        (M::LetGoNoWake, "lend-main", "let_go tells nobody"),
        (
            M::RecallNoPoke,
            "recall",
            "the first thread does not poke its worker",
        ),
        // Not a mutant: to take W for an old offer when a NEWER task computes there. The compare-exchange is still on what the state is now, so it is as safe.
        (
            M::UnlistLate,
            "time-wake-2",
            "who goes on for the time stays in the queue",
        ),
        (
            M::UnlockNoWake,
            "lock-2",
            "unlock: swap(0) gives 2, and it wakes nobody",
        ),
        (
            M::LeaverKeeps,
            "lock-cancel",
            "Line.rest: who was woken and leaves does not wake the next one",
        ),
        (
            M::TakesWithOne,
            "lock-main",
            "wait: who was woken takes the lock with 1, though others may wait",
        ),
        (
            M::SwapNoLine,
            "lock-2",
            "wait: sets 2 before it has the lock of the line",
        ),
        (
            M::DropLeaves,
            "lock-drop",
            "a `drop` or `defer` that waits for a lock is left, as if zx_ctx_hold were not there",
        ),
        (
            M::LockNoPoint,
            "lock-cancel",
            "Mutex.lock: no point before the compare_swap, so who has to end takes a lock that is free",
        ),
    ]
}
