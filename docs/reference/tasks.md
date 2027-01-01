# Tasks

A task is a function or a block that runs at the same time as the code that started it. This chapter covers `spawn`,
channels, `select`, `group`, cancellation and time limits, what tasks may share, and how they're run.

There are no special functions for tasks and no `await`. Any function can run in a task, and one that has to wait, for a
channel or a timer for example, suspends its task and leaves the thread to others.

`spawn`, `group`, `select`, `Channel` and `Task` need no import. The rest of what's used here is in the modules
`std.rt`, `std.sync`, `std.time` and `std.thread`.

## Starting a task

```text
spawn f(a, b)
spawn { ... }
```

`spawn` takes a call or a block, nothing else, and gives a `Task<T>`, where `T` is the type of the result. The method
`wait` returns that result once the task is done.

```zex tasks/spawn.zex
fc price_of(item: str, count: int): int { item.len() * 10 * count }

fc main() ! {
    fix order = "lamp"
    fix goods = spawn price_of(order, 3)
    fix shipping = spawn {
        fix weight = order.len() * 2
        weight + 5
    }
    print("goods: {try goods.wait()}")
    print("shipping: {try shipping.wait()}")
}
```

prints

```text tasks/spawn.out
goods: 120
shipping: 13
```

In `spawn f(a, b)` the arguments are computed first, in the current task. Only the call itself runs in the new one. A
method call or a constructor is a call too: `spawn p.total(3)`.

The value of a block is its last expression. `try` and `fail` inside the block end the task, not the function around it.
`return` isn't allowed there (E0852), and `break` or `continue` can't reach a loop outside the block (E0602).

When a task starts isn't fixed. It may run at once on another thread, or only when the current task waits for something.
Two tasks that both print can do so in either order. The programs in this chapter wait wherever the order matters.

## What a task takes with it

A task can go on after the function that started it has returned, so it can't borrow from that function. It gets values
of its own:

- Variables of a copied type, such as numbers and `str`, are copied into the task.
- Variables of a moved type, such as lists and records, are moved into it. With a block, using the variable is enough,
  and so it is for the object of a method: `spawn p.total(3)` moves `p`. As an argument it's written `own x`, even when
  the parameter only reads. To keep the variable, pass `x.clone()`.

[Ownership](ownership.md) lists which types are copied and which are moved. Here `prices` is gone after the second
`spawn`:

```zex tasks/moved.zex
fc total(prices: [int]): int {
    var sum = 0
    loop p in prices { sum += p }
    sum
}

fc main() ! {
    fix prices = [20, 5, 12]
    fix copy = spawn total(prices.clone())
    fix sum = spawn total(own prices)
    print("{try copy.wait()} {try sum.wait()} {prices.len()}")
}
```

is refused:

```text tasks/moved.err
error[E0701]: use of a moved value
  --> moved.zex:11:48
   |
11 |     print("{try copy.wait()} {try sum.wait()} {prices.len()}")
   |                                                ^^^^^^ `prices` is used after its value was moved
   = note: `prices` is moved at moved.zex:10:31
   = help: give `prices` a new value first, or move `prices.clone()` instead
error: could not compile: 1 error
```

A task may not change a variable that was copied into it, because the change would be lost: `spawn { done += 1 }` with
an outside `var done = 0` is E0856. It doesn't matter whether the change is an assignment, a `mut` argument or a
`mut self` method. Return the new value as the result of the task, or declare a variable inside the block. A variable
that was *moved* into the task may be changed there, if it was declared with `var`.

An argument `mut x` isn't possible either (E0851). Both restrictions are lifted for outside variables in a
[`group`](#group), whose tasks may borrow.

### `Send`

Everything that goes into a task, and its result, must have a type that is `Send`. That is an interface without methods.
You don't implement it: a type is `Send` when all its parts are.

| `Send` | Not `Send` |
|---|---|
| numbers, `bool`, `char`, `str`, `bytes`, `Duration` | `Cell<T>` |
| lists, maps, sets, tuples, arrays, `T?` of `Send` types | raw pointers `*T` |
| records and sum types whose fields are all `Send` | slices and other views |
| `shared T` when `T` is `Send` | function values |
| `Channel`, `Task`, `Mutex`, `RwLock`, `Atomic` | values of an interface type; only an `Error` can be used in a task and be its result, but there is no `Channel<Error>` |
| | anything that holds one of these |

```zex tasks/not_send.zex
fc main() ! {
    fix steps = [3, 5, 8]
    fix last = steps[1..3]
    fix t = spawn { last.len() }
    print(try t.wait())
}
```

is refused, because a slice borrows from the list:

```text tasks/not_send.err
error[E0850]: a value that cannot go to another task
 --> not_send.zex:4:13
  |
4 |     fix t = spawn { last.len() }
  |             ^^^^^^^^^^^^^^^^^^^^ the task uses `last`, and Slice<int> is not `Send`
  = help: make the value in the task, or send what it is made of
error: could not compile: 1 error
```

`shared Cell<int>` is refused in the same way: two threads could change the cell at once. Use an `Atomic` or a `Mutex`
([below](#shared-data)).

Function values are never `Send`, not even a closure written with `own fc` or the name of a function. Calling a function
in the task is fine; passing one to it isn't:

```zex tasks/function_value.zex
fc twice(n: int): int { n * 2 }

fc apply(f: fc(int): int, n: int): int { f(n) }

fc main() ! {
    fix ok = spawn { apply(twice, 4) }
    fix refused = spawn apply(twice, 4)
    print("{try ok.wait()} {try refused.wait()}")
}
```

is refused at the second `spawn` only:

```text tasks/function_value.err
error[E0850]: a value that cannot go to another task
 --> function_value.zex:7:19
  |
7 |     fix refused = spawn apply(twice, 4)
  |                   ^^^^^^^^^^^^^^^^^^^^^ the task uses `$arg0`, and fc(int): int is not `Send`
  = help: call the function before, or make the closure in the task
error: could not compile: 1 error
```

The `$arg0` in the message is the first argument.

A generic function that hands a `T` to a task asks for it with `T: Send`, as in `fc run<T: Send>(own job: T)`. The same
helps with interfaces: the task can't use a parameter `x: Named`, but it can with `fc show<N: Named + Send>(x: N)`.

A type that holds a raw pointer can be declared `type Handle: unsafe Send { ... }`. With that you promise that using it
from several threads is right; the compiler can't check it ([Unsafe code and C](unsafe.md)).

In a program that starts a task or a thread, every type that is an `Error` has to consist of `Send` parts (E0854), since
any error can be the result of a task.

## Waiting for a task

| Method | What it does |
|---|---|
| `t.wait(): T!` | waits until the task is done and gives its result; uses up `t` |
| `t.is_done(): bool` | whether it's done, without waiting |
| `t.cancel()` | asks the task to stop ([Cancelling](#cancelling)) |
| `t.id(): int` | a number for logs, above 0 |

`wait` always returns `T!`, even if the task itself can't fail, because a task can also panic or be cancelled. When the
body has the type `T!`, or `T ! E` with an error type of its own, the task is still a `Task<T>`, and the error comes out
of `wait`. To tell the cases apart, use `err as rt.TaskError`. It gives `none` for an error of the task's own:

```zex tasks/failures.zex
import std.rt

fc parse_row(row: str): int! {
    if row == "" { panic("empty row") }
    try row.to_int()
}

fc describe(e: Error): str {
    match e as rt.TaskError {
        none -> "error: {e.message()}"
        Panicked(message) -> "panic: {message}"
        Cancelled -> "cancelled"
    }
}

fc main() {
    loop row in ["12", "x", ""] {
        fix t = spawn parse_row(row)
        fix n = t.wait() else {
            print(describe(err))
            continue
        }
        print("read {n}")
    }
}
```

prints

```text tasks/failures.out
read 12
error: invalid integer: "x"
panic: empty row
```

`message()` of a `TaskError` is "the task panicked: empty row" or "the task was cancelled".

`wait` takes the task as its owner, so it can be called only once, and not on an element of a list or a field. `Task`
has no `clone`. To wait for a list of tasks, loop over it with `own`:

```zex tasks/many.zex
fc square(n: int): int { n * n }

fc main() ! {
    var tasks: [Task<int>] = []
    loop n in 1..=4 { tasks.push(spawn square(n)) }
    loop t in own tasks { print(try t.wait()) }
}
```

prints

```text tasks/many.out
1
4
9
16
```

### Tasks nobody waits for

Dropping a `Task` doesn't stop it. The task runs on by itself and its result is thrown away. If it panics, the message
goes to stderr and the program continues.

An error is different: it must not get lost by accident. A `spawn` as a statement of its own is only allowed when the
task can't fail:

```zex tasks/lost.zex
fc save(name: str) ! {
    if name == "" { fail error("no name") }
}

fc main() {
    spawn save("ann")
}
```

is refused:

```text tasks/lost.err
error[E0853]: the error of a task is lost
 --> lost.zex:6:5
  |
6 |     spawn save("ann")
  |     ^^^^^^^^^^^^^^^^^ this task can end with an error, and nobody will hear of it
  = help: keep the task and `wait` for it, or write `fix _ = spawn ...`
error: could not compile: 1 error
```

`fix _ = spawn save("ann")` says that the error doesn't matter. Inside a `group` the plain statement is allowed.

### When `main` ends

The program doesn't wait for tasks that are still running when `main` returns, or fails. They're cancelled, and get 5
seconds to clean up. If some need longer, the program prints a warning such as `warning: 1 tasks did not end in time` to
stderr and ends anyway. The exit code stays that of `main`. A task that hadn't started yet never runs. After a panic in
`main` the tasks are cancelled in the same way, and the exit code is 101.

## Channels

A channel is a queue that passes values from one task to another.

```text
Channel<T>()
Channel<T>(capacity: n)
```

`T` must be `Send` (E0417). With a capacity of `n`, up to `n` values can lie in the channel before a sender has to wait.
Without one the capacity is 0: every `send` waits until somebody receives the value. A negative capacity is a panic.

```zex tasks/channel.zex
import std.rt

fc count_to(n: int, out: rt.Sender<int>) {
    loop i in 1..=n { out.send(i) else break }
    out.close()
}

fc main() {
    fix numbers = Channel<int>(capacity: 2)
    spawn count_to(4, numbers.sender())
    var sum = 0
    loop n in numbers { sum += n }
    print("sum {sum}, closed {numbers.is_closed()}")
}
```

prints

```text tasks/channel.out
sum 10, closed true
```

A `Channel` is a handle. Copying it, or using it in a task, gives another handle to the same channel. The channel goes
away with its last handle.

| Method | What it does |
|---|---|
| `ch.send(v): !` | waits while the channel is full, then puts `v` in; fails with `rt.Closed` if the channel is closed |
| `ch.recv(): T?` | waits while the channel is empty, then takes the oldest value; `none` when it's closed and empty |
| `ch.close()` | closes the channel; doing it again has no effect |
| `ch.len(): int`, `ch.capacity(): int`, `ch.is_closed(): bool` | how things are at this moment |
| `ch.sender(): rt.Sender<T>` | the same channel, without `recv` |
| `ch.receiver(): rt.Receiver<T>` | the same channel, without `send` |
| `ch.each(): Seq<own T>` | the received values as a sequence |

`send` takes ownership: a variable of a moved type is sent with `own`, and it's gone even if the channel turns out to be
closed. `len`, `capacity`, `is_closed` and `close` exist on both ends.

`loop v in ch { }` receives until the channel is closed and empty. If nobody closes it, the loop waits forever, so the
side that sends should call `close` when it's done. Values that were in the channel when it was closed can still be
received:

```zex tasks/closed.zex
fc main() ! {
    fix letters = Channel<str>(capacity: 3)
    try letters.send("a")
    try letters.send("b")
    letters.close()
    letters.send("c") else { print("not sent: {err.message()}") }
    print("{letters.len()} of {letters.capacity()}")
    print(letters.recv() else "nothing")
    print(letters.recv() else "nothing")
    print(letters.recv() else "nothing")
}
```

prints

```text tasks/closed.out
not sent: the channel is closed
2 of 3
a
b
nothing
```

A `send` that is waiting when the channel is closed fails too.

### Deadlock

When every task of the program is waiting for another one, nothing can ever happen again. The program then stops with
exit code 101:

```zex tasks/deadlock.zex
fc main() ! {
    fix ch = Channel<int>()
    try ch.send(1)
    print("sent")
}
```

```text tasks/deadlock.panic
panic: deadlock: all tasks are blocked
```

This only catches the case where *all* tasks are stuck. If two wait for each other while a third is running or sleeping,
there's no message. There's also none in a program that gives C one of its own functions, by `@export` or as a pointer,
since C might call it from a thread that Zex doesn't know about. Such a program just hangs.

## `select`

`select` waits for several things at once and runs the arm of the first one that's ready.

```text
select {
    v = ch.recv() -> ...
    ok = ch.send(x) -> ...
    r = t.wait() -> ...
    after 5s -> ...
}
```

```zex tasks/select.zex
import std.time

fc main() ! {
    fix orders = Channel<str>(capacity: 1)
    fix empty = select {
        order = orders.recv() -> order else "closed"
        else -> "no order yet"
    }
    print(empty)

    fix late = select {
        order = orders.recv() -> order else "closed"
        after 5ms -> "waited in vain"
    }
    print(late)

    fix cook = spawn {
        time.sleep(5ms)
        "soup"
    }
    select {
        orders.recv() -> print("an order")
        dish = cook.wait() -> print("ready: {dish else "nothing"}")
    }
}
```

prints

```text tasks/select.out
no order yet
waited in vain
ready: soup
```

An arm starts with one of three operations. The name before `=` holds the result:

| Operation | Type of the name | Without a name |
|---|---|---|
| `ch.recv()` | `T?`, `none` when the channel is closed and empty | the value is thrown away |
| `ch.send(v)` | `bool`, `false` when the channel is closed and `v` was dropped | sending to a closed channel is a panic |
| `t.wait()` | `T!` | not allowed, the error would be lost |

`ch` can be a `Channel` or one of its ends. `t` has to be a variable, not an element or a call. Besides these arms there
can be one of two others, in any position:

- `after d ->` runs when no arm was ready within the `Duration` `d`. With zero or a negative duration it runs at once,
  unless another arm is ready.
- `else ->` runs right away when no arm is ready. This is how you try to send or receive without waiting; channels have
  no separate methods for it.

A `select` with neither waits as long as it takes. One that has only `after` or only `else`, or no arms, is refused, and
so is one with both. Arms are separated by line ends or commas. If several arms are ready, one of them is chosen at
random, so that none is left out for good. A closed channel is always ready.

The channels, the values to send and the duration are computed before the waiting starts, from top to bottom, for all
arms, including those that won't be chosen.

`select` is an expression, like `match`: used as a value, its arms must have the same type. `break`, `continue`,
`return` and `try` in an arm act on the code around the `select`:

```zex tasks/select_loop.zex
fc main() ! {
    fix jobs = Channel<str>()
    fix failures = Channel<int>(capacity: 4)
    fix worker = spawn {
        loop {
            select {
                job = jobs.recv() -> {
                    fix name = job else break
                    if name == "bad" { try failures.send(name.len()) }
                    print("did {name}")
                }
                after 60s -> break
            }
        }
        "worker is done"
    }
    loop name in ["wash", "bad", "dry"] { try jobs.send(name) }
    jobs.close()
    print(try worker.wait())
    print("{failures.len()} failed")
}
```

prints

```text tasks/select_loop.out
did wash
did bad
did dry
worker is done
1 failed
```

`own v` in a `send` moves the value only if that arm is chosen. The other arms can still use it. After the `select` it
counts as moved, whichever arm ran. The same holds for a task in `t.wait()`: another arm may cancel it, but after the
`select` it's gone.

```zex tasks/select_send.zex
fc offer(shelf: Channel<[str]>, own books: [str]): str {
    select {
        ok = shelf.send(own books) -> if ok { "placed" } else { "shelf is closed" }
        else -> "no room for {books.len()}"
    }
}

fc main() {
    fix shelf = Channel<[str]>(capacity: 1)
    print(offer(shelf, ["Emma"]))
    print(offer(shelf, ["Ulysses", "Dracula"]))
    fix _first = shelf.recv()
    shelf.close()
    print(offer(shelf, ["Middlemarch"]))
}
```

prints

```text tasks/select_send.out
placed
no room for 2
shelf is closed
```

Anything else at the start of an arm is an error:

```zex tasks/select_len.zex
fc main() {
    fix ch = Channel<int>(capacity: 1)
    fix t = spawn { 1 }
    select {
        n = ch.len() -> print(n)
        t.wait() -> print("done")
    }
}
```

is refused:

```text tasks/select_len.err
error[E0855]: an arm that a `select` cannot wait for
 --> select_len.zex:5:13
  |
5 |         n = ch.len() -> print(n)
  |             ^^^^^^^^ a `select` cannot wait for this
  = help: an arm begins with `ch.recv()`, `ch.send(...)` or `t.wait()`
error[E0855]: an arm that a `select` cannot wait for
 --> select_len.zex:6:9
  |
6 |         t.wait() -> print("done")
  |         ^^^^^^^^ the result of the task is lost
  = help: name it: `r = t.wait() -> ...`
error: could not compile: 2 errors
```

## `group`

`group { }` runs a block and then waits for every task that was started in it. No task outlives the block, so its tasks
can borrow variables from outside it instead of moving them, and even change them:

```zex tasks/group.zex
fc main() {
    fix marks = [7, 9, 4, 10]
    var sum = 0
    var best = 0
    group {
        spawn { loop m in marks { sum += m } }
        spawn { loop m in marks { best = best.max(m) } }
    }
    print("sum {sum}, best {best}")

    fix count = group {
        fix high = spawn { marks.each().filter(fc(m) { m > 6 }).count() }
        high.wait() else 0
    }
    print("above 6: {count}")
}
```

prints

```text tasks/group.out
sum 30, best 10
above 6: 3
```

The value of a group is the value of its block, available once all tasks are done. A `spawn` belongs to the group when
it's written in the block, also inside an `if`, `loop` or `match` there. A `spawn` in a function that the block calls,
or in a closure or another `spawn` block, doesn't.

The rules of borrowing are those of [Ownership](ownership.md), and a borrow lasts to the end of the group, even if you
have waited for the task before that. Many tasks may read a variable, or one may change it while nobody else touches it.
Views and slices are allowed in a group, too, when what they borrow is `Send`. Function values and interface values
aren't.

```zex tasks/group_two.zex
fc main() {
    var names = ["ann"]
    group {
        spawn { names.push("bob") }
        spawn { names.push("cho") }
    }
    print(names)
}
```

is refused:

```text tasks/group_two.err
error[E0706]: use while borrowed with `mut`
 --> group_two.zex:5:9
  |
5 |         spawn { names.push("cho") }
  |         ^^^^^^^^^^^^^^^^^^^^^^^^^^^ cannot use `spawn { names.push("cho") }` while it is borrowed with `mut`
  = note: borrowed by `spawn { names.push("bob") }` at group_two.zex:4:9
  = note: the borrow is used later at group_two.zex:5:9
  = help: change it through the `mut` borrow, or after the borrow's last use
error: could not compile: 1 error
```

Give each task a variable of its own, or put the list in a `Mutex`. Variables declared *inside* the block are moved or
copied into its tasks as with an ordinary `spawn`.

### Errors in a group

In a group, a task that can fail may be started as a plain statement. The group then has the type `T!`, and you handle
its error with `try` or `else`. The first task that fails cancels the others, and its error becomes the error of the
group. A task whose handle you keep doesn't do that: its error is yours to handle, and if you never wait for it, it's
lost silently.

Leaving the block early, by `return`, `break`, `fail`, a failed `try` or a panic, also cancels the tasks that are still
running, and waits for them to stop.

```zex tasks/group_errors.zex
fc check(age: int) ! {
    if age < 0 { fail error("age {age} is below zero") }
}

fc check_all(ages: [int]) ! {
    try group {
        loop age in ages { spawn check(age) }
    }
    print("all {ages.len()} are fine")
}

fc sum_of(ages: [int]): int! {
    group {
        var tasks: [Task<int>] = []
        loop age in ages {
            tasks.push(
                spawn {
                    try check(age)
                    age
                },
            )
        }
        var sum = 0
        loop t in own tasks { sum += try t.wait() }
        sum
    }
}

fc main() {
    check_all([30, 4]) else { print(err.message()) }
    check_all([30, -4]) else { print(err.message()) }
    print(sum_of([30, 4]) else -1)
    print(sum_of([30, -4]) else -1)
}
```

prints

```text tasks/group_errors.out
all 2 are fine
age -4 is below zero
34
-1
```

One trap: when the last thing in the block is a `spawn`, and the value of the group is used, that value is the `Task`.
`try group { spawn check(4) }` is therefore refused (E0411), because a task isn't something that can fail. A loop around
the `spawn`, as in `check_all`, or another expression after it, avoids that.

## Cancelling

`t.cancel()` asks a task to stop. The task doesn't stop at once, but at the next point where it could be suspended:

- receiving from or sending to a channel, `select`, `wait`, and the end of a `group`;
- taking a lock with `lock`, `read`, `write` or `acquire`, even if it's free;
- `time.sleep`, unless the time is 0, `rt.blocking`, and reading and writing in the standard library where that can
  wait;
- `rt.yield_now()`.

There it leaves all its functions, much as with a panic but without a message. `defer` blocks run and values are
dropped. `wait` then fails with `rt.TaskError.Cancelled`.

```zex tasks/cancel.zex
import std.time

type Lamp: Drop {
    room: str

    fc drop(mut self) { print("{self.room}: lamp off") }
}

fc main() {
    fix lit = Channel<bool>()
    fix t = spawn {
        fix _lamp = Lamp(room: "hall")
        defer { print("hall: door closed") }
        lit.send(true) else {}
        time.sleep(1h)
        print("never printed")
    }
    fix _ready = lit.recv()
    t.cancel()
    t.wait() else { print(err.message()) }
}
```

prints

```text tasks/cancel.out
hall: door closed
hall: lamp off
the task was cancelled
```

A task can't catch or refuse this. The code of a `defer` or a `drop` does run to its end, though, even if it waits for
something itself; the task stops after that. Cancelling a task also cancels the groups it has open, but not tasks that
it started outside a group. Cancelling a task that is done has no effect, and one that hasn't started never runs.

A long computation without such a point doesn't notice. Call `rt.yield_now()` in it now and then. It can also ask with
`rt.cancelled()`, which returns a `bool`, but asking alone isn't enough if `main` is to do the cancelling, see [How
tasks are run](#how-tasks-are-run).

## Time limits

`time.timeout(d, f)` calls `f` in the current task and stops it when it takes longer than `d`. It returns the result of
`f`, or fails with `time.TimedOut`.

```zex tasks/timeout.zex
import std.time

fc answer(delay: Duration): str! {
    time.sleep(delay)
    if delay == 1ms { fail error("bad line") }
    "hello"
}

fc main() {
    loop delay in [0ms, 1ms, 1h] {
        fix text = time.timeout(1s, fc(): str! { try answer(delay) }) else {
            fix late = err as time.TimedOut != none
            print("late: {late}, {err.message()}")
            continue
        }
        print(text)
    }
}
```

prints

```text tasks/timeout.out
hello
late: false, bad line
late: true, timed out
```

The type of `f` is `fc(): T!`, so the closure usually needs its return type written out, `fc(): int! { ... }`. It may
borrow from around it. An error that `f` returns itself is passed on, and a panic goes through. When time is up, `f`
leaves in the same way as a cancelled task: at the next point where it could be suspended, with clean-up. A computation
that never waits isn't interrupted, and if `f` ends without such a point, its result counts even when time is up. Limits
can be nested; the one that runs out first counts.

## Panics

A panic ends only the task it happens in, after its `defer` and `drop` code. Whoever waits for the task gets
`rt.TaskError.Panicked` with the message. In a group, a panic that nobody has waited for cancels the other tasks and
then goes on in the task that opened the group:

```zex tasks/group_panic.zex
fc main() {
    group {
        fix t = spawn { panic("no paper") }
        t.wait() else { print(err.message()) }
    }
    group {
        spawn { panic("no ink") }
    }
    print("never printed")
}
```

prints

```text tasks/group_panic.out
the task panicked: no paper
```

and ends with exit code 101 and

```text tasks/group_panic.panic
panic: no ink
  at group_panic.zex:7:17
```

Running out of stack isn't an ordinary panic. It ends the whole program, with a message such as
`panic: stack overflow in task 1; raise [runtime] stack`.

A program with `panic = "abort"` in its `zex.toml` can't have tasks or threads (E0859).

## Shared data

Channels are for passing work and results along. When several tasks need the same piece of state, put it in one of these
types from `std.sync`. They are `Send`, and their methods work through a borrow for reading, so a `static`, a `shared`
value or a variable outside a `group` can hold them.

```zex tasks/shared.zex
import std.sync.{Atomic, Mutex}

static SOLD: Atomic<int> = Atomic(0)

type Till {
    coins: int = 0
    last: str = ""
}

fc main() ! {
    fix till = shared Mutex(Till())
    group {
        loop _ in 0..5 {
            spawn {
                SOLD.add(1)
                till.lock().coins += 2
            }
        }
    }
    fix clerk = spawn {
        with t = till.lock() {
            t.last = "clerk"
            t.coins -= 3
        }
    }
    try clerk.wait()
    with t = till.lock() { print("{t.coins} coins, last: {t.last}") }
    print("{SOLD.load()} sold")
}
```

prints

```text tasks/shared.out
7 coins, last: clerk
5 sold
```

| Type | Methods |
|---|---|
| `Mutex(value)` | `lock()` lends the value for changing, to one task at a time |
| `RwLock(value)` | `read()` lends it to any number of readers, `write()` to one writer |
| `Atomic(value)` | an integer or `bool` that changes in single steps, see below |
| `Once()` | `get(f)` lends a value that the first call makes with `f` |
| `Semaphore(permits: n)` | `with s.acquire() { }` lets at most `n` tasks into such blocks at a time |

`std.sync` also has `Condition`, `Barrier` and `SyncMap`.

The value is inside the lock, and lending ([Lending](lending.md)) is the only way to reach it. `till.lock().coins += 2`
holds the lock for that statement, `with t = till.lock() { }` for the block. The lock is given back on every way out,
including a panic, and there's no mark that a panic happened: another task may find a value that's only half changed.
Taking a lock a second time in the same task waits forever, which is a deadlock.

`lock_timeout(d)`, `read_timeout(d)`, `write_timeout(d)` and `acquire_timeout(d)` fail with `time.TimedOut` when they
take too long. `try_lock()`, `try_read()`, `try_write()` and `try_acquire()` fail with `sync.Busy` instead of waiting.
Because they can fail, they're used with `try`: `with t = try till.try_lock() { }`.

`Atomic<T>` works for the integer types and `bool`. It has `load()`, `store(v)`, `swap(v)`, `add(n)`, `sub(n)` and
`compare_swap(expected, new)`. `swap`, `add` and `sub` return the value from before. `add` and `sub` are for integers
only and wrap around on overflow, unlike `+` and `-`. `compare_swap` stores `new` only if the value is `expected`, and
says whether it did. All of them are sequentially consistent. `load_with(order)` and `store_with(v, order)` take a
weaker `Order` from `core.atomic`: `Relaxed`, `Acquire` for loads, `Release` for stores. The wrong one of these two is a
panic.

## How tasks are run

Tasks are spread over a number of worker threads, by default as many as the machine has processors. A task keeps its
thread until it reaches one of the points listed under [Cancelling](#cancelling), or ends. The compiler doesn't add such
points to loops. If a task computes for longer than about a millisecond while others are queued behind it, an extra
thread takes over the queue, but there are at most as many extra threads as workers.

`main` is different: it runs on the first thread of the program and nowhere else. While it waits, another task may run there. If that task computes without a pause, `main` can't go on until the task is done, not even to cancel it. A loop such as `loop !rt.cancelled() {}` in a task can therefore keep the program from ever ending. With `rt.yield_now()` in the loop, or the loop in `rt.blocking`, `main` goes on.

For a computation that takes long, or a C function that blocks, use `rt.blocking(f)`. It runs `f` on a thread from a
separate pool, suspends the task until `f` is done, and returns its result. `f` may borrow from around it.

```zex tasks/blocking.zex
import std.rt

fc digits_of(n: int): int {
    var left = n
    var count = 0
    loop left > 0 {
        left /= 10
        count += 1
    }
    count
}

fc main() {
    fix big = 123_456_789
    print(rt.blocking(fc() { digits_of(big) }))
    print("task {rt.task_id()}, cancelled {rt.cancelled()}")
}
```

prints

```text tasks/blocking.out
9
task 0, cancelled false
```

| Function of `std.rt` | What it does |
|---|---|
| `rt.yield_now()` | lets other tasks run |
| `rt.blocking(f)` | runs `f` where it may take long |
| `rt.cancelled(): bool` | whether the current task has been asked to stop, or is out of time |
| `rt.task_id(): int` | the number of the current task, 0 for `main` |
| `rt.workers(): int` | how many workers there are |

### Settings

The table `[runtime]` in `zex.toml` changes how the tasks of a program run:

| Key | Default | Meaning |
|---|---|---|
| `workers` | number of processors | worker threads, 1 to 1024 |
| `blocking_threads` | 64 | the most threads for `rt.blocking`, files and host names together, 1 to 4096 |
| `stack` | `"256kb"` | stack of each task, `"64kb"` to `"256mb"`; four times as much in a debug build |
| `exit_grace` | `"5s"` | how long tasks may clean up after `main` has ended, `"0s"` to `"60m"` |

A stack doesn't grow. The size is a limit, and a deep recursion needs more than the default:

```toml tasks/settings/zex.toml
[package]
name = "settings"
version = "0.1.0"

[runtime]
workers = 2
stack = "4mb"
exit_grace = "1s"
```

```zex tasks/settings/src/main.zex
import std.rt

fc depth(n: int): int { if n == 0 { 0 } else { 1 + depth(n - 1) } }

fc main() ! {
    fix t = spawn depth(20_000)
    print("{rt.workers()} workers, depth {try t.wait()}")
}
```

prints

```text tasks/settings.out
2 workers, depth 20000
```

The environment variable `ZEX_WORKERS` overrides `workers` when the program runs. A value that isn't a number above 0 is
ignored, and one above 1024 counts as 1024. A single file without a package has the defaults.

### Threads

`std.thread` starts threads of the operating system. `thread.spawn(own fc() { ... })` returns a `Thread<T>`, and
`join()` waits for it like `wait` does for a task. The closure has to be written in the call. `thread.scope(f)` is for
threads what `group` is for tasks: those started in its closure may borrow, and have ended when it returns.

```zex tasks/threads.zex
import std.thread

fc main() ! {
    fix words = ["to", "be"]
    var letters = 0
    var longest = 0
    thread.scope(fc() {
        thread.spawn(fc() { loop w in words { letters += w.len() } })
        thread.spawn(fc() { loop w in words { longest = longest.max(w.len()) } })
    })
    print("{letters} letters, longest {longest}")
    fix th = thread.spawn(own fc() { words.len() })
    print("{try th.join()} words")
}
```

prints

```text tasks/threads.out
4 letters, longest 2
2 words
```

The types of `std.sync` and channels work between threads and tasks alike.

### Known limits

The compiler is strict with a task in a group that uses a view or an interface value that is part of something else, and
refuses some such programs. When `blocking_threads` calls hang and never return, later ones wait for a free thread; see
the [release notes](../RELEASE-0.x.md#the-library-and-the-runtime).

`zex run --interp` can't run tasks. A program that reaches a `spawn`, a `group`, a channel, a lock, an `Atomic` or
`time.timeout` in the interpreter stops with a panic. Checking such a program with `zex check` works as usual.

## What the compiler refuses

| Code | When |
|---|---|
| [E0850](../ERRORS.md#e0850-a-value-that-cannot-go-to-another-task) | a task or thread uses, or returns, a value that isn't `Send` |
| [E0851](../ERRORS.md#e0851-mut-argument-of-a-task) | a `mut` argument in a `spawn` outside a `group`, or of a variable of the group itself |
| [E0852](../ERRORS.md#e0852-return-in-a-spawn-block) | `return` in a `spawn` block |
| [E0853](../ERRORS.md#e0853-the-error-of-a-task-is-lost) | a task that can fail is started as a statement, outside a `group` |
| [E0854](../ERRORS.md#e0854-an-error-type-that-cannot-leave-its-task) | an `Error` type with a part that isn't `Send`, in a program with tasks or threads |
| [E0855](../ERRORS.md#e0855-an-arm-that-a-select-cannot-wait-for) | an arm of a `select` that it can't wait for, or a wrong set of arms |
| [E0856](../ERRORS.md#e0856-a-change-to-the-copy-of-a-variable-in-a-task) | a task changes its copy of an outside variable |
| [E0857](../ERRORS.md#e0857-a-change-from-parts-that-run-at-the-same-time) | a closure given to `std.par` changes a variable outside it |
| [E0858](../ERRORS.md#e0858-a-threadscope-that-cannot-see-its-threads) | the closure of `thread.scope` isn't written in the call |
| [E0859](../ERRORS.md#e0859-tasks-or-threads-with-panic--abort) | tasks or threads in a program with `panic = "abort"` |

The use of a moved value (E0701) and conflicting borrows (E0705, E0706) are explained in [Ownership](ownership.md).
