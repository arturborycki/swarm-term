//! Runs a script's Lua: the script (or action) itself, and the handlers,
//! timers and output callbacks it sets.
//!
//! Each runs as a task of its own. One task runs Lua at a time: it holds the
//! baton, and gives it up only while it waits ([`idle_until`]: `swarm.sleep`,
//! `swarm.wait`, `swarm.exec`…), so the others go on meanwhile and code
//! between two waits is never interrupted. A function never runs twice at
//! once: its next event waits until it has returned, and a repeating timer
//! that comes due meanwhile is skipped.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::future::{poll_fn, Future};
use std::pin::Pin;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::task::Poll;

use anyhow::{bail, Result};
use mlua::Function;
use tokio::sync::Notify;
use tokio::time::Instant;

use super::events::{Item, MAX_PENDING};
use super::{ctx_table, event_table, exec, more, report, serve, until_next, Queued, Runtime, Shared, State};
use crate::watch::Event;

/// Events kept once the script itself has returned, for handlers that wait.
const KEPT_WHILE_LISTENING: usize = 1000;

/// What belongs to one running piece of Lua.
pub struct Task {
    id: u64,
    /// The function it runs, by address; `None` for the script or action itself.
    function: Option<usize>,
    /// The session API calls act on by default.
    pub session: Option<String>,
    /// Events since it started that its `swarm.wait` hasn't returned.
    inbox: RefCell<VecDeque<(u64, Rc<Event>)>>,
    wake: Notify,
    /// Waiting, without the baton.
    parked: Cell<bool>,
    /// Done waiting, and wants the baton back.
    ready: Cell<bool>,
    /// While an action the app started runs: what `swarm.app.queue` asked for.
    pub(super) queued: RefCell<Option<Vec<Queued>>>,
}

impl Task {
    fn new(id: u64, function: Option<usize>, session: Option<String>) -> Rc<Task> {
        Rc::new(Task {
            id,
            function,
            session,
            inbox: RefCell::default(),
            wake: Notify::new(),
            parked: Cell::new(false),
            ready: Cell::new(false),
            queued: RefCell::new(None),
        })
    }

    fn deliver(&self, seq: u64, ev: &Rc<Event>) {
        let mut inbox = self.inbox.borrow_mut();
        if inbox.len() >= MAX_PENDING {
            inbox.pop_front();
        }
        inbox.push_back((seq, ev.clone()));
        self.wake.notify_one();
    }
}

enum Call {
    Event { seq: u64, ev: Rc<Event>, trigger: Option<u64> },
    Timer { id: u64, repeats: bool },
    Output { data: Vec<u8>, exec: Rc<exec::Exec> },
    Request { req: serve::Request, reply: tokio::sync::oneshot::Sender<serve::Reply> },
}

/// A function to call once it, and the baton, are free.
struct Job {
    id: u64,
    f: Function,
    call: Call,
}

struct Logged {
    seq: u64,
    ev: Rc<Event>,
    /// The tasks' functions whose `swarm.wait` returned it (`None`: the script).
    taken: Vec<Option<usize>>,
}

/// The scheduler's part of the script's state.
pub struct Sched {
    current: Rc<Task>,
    baton: Option<u64>,
    live: Vec<Rc<Task>>,
    jobs: VecDeque<Job>,
    log: VecDeque<Logged>,
    next_id: u64,
    next_seq: u64,
    /// Something changed that the loop should look at again.
    changed: Rc<Notify>,
    /// A loop is running ([`Runtime::drive`]), so queued calls will happen.
    driving: bool,
    /// The script's own session was removed: the calls that told its handlers.
    primary_gone: Option<Vec<u64>>,
}

impl Sched {
    pub fn new(session: Option<String>) -> Sched {
        Sched {
            current: Task::new(0, None, session),
            baton: None,
            live: Vec::new(),
            jobs: VecDeque::new(),
            log: VecDeque::new(),
            next_id: 1,
            next_seq: 1,
            changed: Rc::new(Notify::new()),
            driving: false,
            primary_gone: None,
        }
    }

    fn id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn push(&mut self, f: Function, call: Call) -> u64 {
        let id = self.id();
        self.jobs.push_back(Job { id, f, call });
        id
    }

    /// Has the loop look at timers, `swarm.stop` and waiting calls again.
    pub fn changed(&self) {
        self.changed.notify_one();
    }

    pub fn current(&self) -> Rc<Task> {
        self.current.clone()
    }

    /// Drops calls of timer `id` that haven't started; whether there were any.
    pub fn cancel_timer(&mut self, id: u64) -> bool {
        let before = self.jobs.len();
        self.jobs.retain(|j| !matches!(j.call, Call::Timer { id: t, .. } if t == id));
        self.jobs.len() < before
    }

    pub fn timer_waits(&self, id: u64) -> bool {
        self.jobs.iter().any(|j| matches!(j.call, Call::Timer { id: t, .. } if t == id))
    }

    fn release(&mut self, task: &Task) {
        if self.baton == Some(task.id) {
            self.baton = None;
            self.changed.notify_one();
        }
    }
}

fn address(f: &Function) -> usize {
    f.to_pointer() as usize
}

/// Waits for `fut` (or `deadline`) while other handlers, timers and callbacks
/// run. `None`: the deadline passed first.
pub(crate) async fn idle_until<T>(st: &Shared, fut: impl Future<Output = T>, deadline: Option<Instant>) -> Option<T> {
    let me = st.borrow().sched.current();
    me.parked.set(true);
    st.borrow_mut().sched.release(&me);
    let timeout = async {
        match deadline {
            Some(d) => tokio::time::sleep_until(d).await,
            None => std::future::pending().await,
        }
    };
    let out = tokio::select! {
        biased;
        out = fut => Some(out),
        _ = timeout => None,
    };
    // The loop polls every task again whenever the baton is released.
    me.ready.set(true);
    poll_fn(|_| {
        let mut s = st.borrow_mut();
        if s.sched.baton.is_some() {
            return Poll::Pending;
        }
        s.sched.baton = Some(me.id);
        Poll::Ready(())
    })
    .await;
    me.ready.set(false);
    me.parked.set(false);
    out
}

pub(crate) enum Next {
    Event(u64, Rc<Event>),
    Lost(String),
    Timeout,
}

/// The next event after number `seen` that this task hasn't taken, as it arrives.
pub(crate) async fn next_event(st: &Shared, seen: u64, deadline: Option<Instant>) -> Next {
    let me = st.borrow().sched.current();
    loop {
        {
            let inbox = me.inbox.borrow();
            let at = inbox.partition_point(|(seq, _)| *seq <= seen);
            if let Some((seq, ev)) = inbox.get(at) {
                return Next::Event(*seq, ev.clone());
            }
        }
        if let Some(why) = st.borrow().lost.clone() {
            return Next::Lost(why);
        }
        if deadline.is_some_and(|d| Instant::now() >= d) {
            return Next::Timeout;
        }
        idle_until(st, me.wake.notified(), deadline).await;
    }
}

/// `swarm.wait` returned event `seq`: the task doesn't see it again, and its
/// own function isn't called for it.
pub(crate) fn take_event(st: &Shared, seq: u64) {
    let mut s = st.borrow_mut();
    let me = s.sched.current();
    me.inbox.borrow_mut().retain(|(n, _)| *n != seq);
    if let Some(l) = s.sched.log.iter_mut().find(|l| l.seq == seq) {
        l.taken.push(me.function);
    }
    if let Some(f) = me.function {
        s.sched.jobs.retain(|j| !(address(&j.f) == f && matches!(j.call, Call::Event { seq: n, .. } if n == seq)));
    }
}

/// Calls `f` for events of `kind` that came before the script set it: one it
/// caused itself (`swarm.new`, then `swarm.on("created", …)`) isn't missed.
pub(crate) fn replay(st: &mut State, kind: &str, f: &Function) {
    if st.sched.current.function.is_some() {
        return;
    }
    let missed: Vec<(u64, Rc<Event>)> = st
        .sched
        .log
        .iter()
        .filter(|l| l.taken.is_empty() && (kind == "*" || kind == l.ev.kind) && st.in_scope(&l.ev.id))
        .map(|l| (l.seq, l.ev.clone()))
        .collect();
    for (seq, ev) in missed {
        st.sched.push(f.clone(), Call::Event { seq, ev, trigger: None });
    }
    st.sched.changed();
}

/// Whether output of `e` still has to reach its callbacks, so that waiting for
/// `e` should wait for them too (but not inside one of them).
pub(crate) fn awaits_callbacks(st: &Shared, e: &exec::Exec) -> bool {
    let s = st.borrow();
    let own = |f: &Option<Function>| f.as_ref().is_some_and(|f| s.sched.current.function == Some(address(f)));
    s.sched.driving && !own(&e.stdout_cb) && !own(&e.stderr_cb)
}

/// The script or action itself.
type Main<'a, T> = (&'a Rc<Task>, Pin<&'a mut dyn Future<Output = T>>);

type Running = Pin<Box<dyn Future<Output = mlua::Result<()>>>>;

/// A call that has started.
pub struct Started {
    task: Rc<Task>,
    job: u64,
    timer: Option<u64>,
    output: Option<Rc<exec::Exec>>,
    fut: Running,
}

/// Why [`Runtime::drive`] returned.
pub(crate) enum End<T> {
    /// The script or action returned.
    Main(T),
    /// `swarm.stop`.
    Stopped,
    /// Nothing is left to wait for, or the script's session is gone.
    Over,
    Deadline,
    Interrupted,
}

/// Polls `fut` as `task`, if it may run: it has the baton, or is waiting.
fn poll_as<T>(st: &Shared, task: &Rc<Task>, fut: Pin<&mut dyn Future<Output = T>>, cx: &mut std::task::Context<'_>) -> Poll<T> {
    let before = {
        let mut s = st.borrow_mut();
        if !task.parked.get() && s.sched.baton != Some(task.id) {
            return Poll::Pending;
        }
        std::mem::replace(&mut s.sched.current, task.clone())
    };
    let out = fut.poll(cx);
    st.borrow_mut().sched.current = before;
    out
}

impl Runtime {
    /// A task for the script or action itself.
    pub(crate) fn main_task(&self) -> Rc<Task> {
        let mut s = self.state.borrow_mut();
        let (id, session) = (s.sched.id(), s.session.clone());
        Task::new(id, None, session)
    }

    /// Runs `main` to its end as `task`, with handlers and timers going on
    /// while it waits. `None`: `swarm.stop` ended it.
    pub(crate) async fn run_main<T>(&self, task: &Rc<Task>, main: impl Future<Output = T>) -> Result<Option<T>> {
        let mut main = Box::pin(main);
        match self.drive(Some((task, main.as_mut())), true, None).await? {
            End::Main(out) => Ok(Some(out)),
            _ => Ok(None),
        }
    }

    /// Whether calls are running or waiting to.
    pub(crate) fn busy(&self) -> bool {
        !self.started.borrow().is_empty() || !self.state.borrow().sched.jobs.is_empty()
    }

    /// The loop: until `main` returns, or without one until the script is over.
    /// `all`: the script outlives its session.
    pub(crate) async fn drive<T>(
        &self,
        mut main: Option<Main<'_, T>>,
        all: bool,
        deadline: Option<Instant>,
    ) -> Result<End<T>> {
        let mut rx = self.rx.lock().await;
        let changed = {
            let mut s = self.state.borrow_mut();
            s.sched.driving = true;
            if let Some((task, _)) = &main {
                s.sched.baton = Some(task.id);
                s.sched.live.push((*task).clone());
            }
            s.sched.changed.clone()
        };
        let listening = main.is_none();
        let ctrl_c = async {
            if listening {
                let _ = tokio::signal::ctrl_c().await;
            } else {
                std::future::pending::<()>().await;
            }
        };
        tokio::pin!(ctrl_c);
        loop {
            if self.stopped().is_some() {
                return Ok(End::Stopped);
            }
            if listening {
                if !all && self.primary_told() {
                    return Ok(End::Over);
                }
                let s = self.state.borrow();
                if let (Some(why), false) = (&s.lost, s.handlers.is_empty()) {
                    bail!("{why}");
                }
                drop(s);
                if !self.has_work() {
                    return Ok(End::Over);
                }
            }
            self.queue_due_timers();
            self.start_next();
            let next_timer = self.state.borrow().timers.iter().map(|t| t.due).min();
            let run_main = poll_fn(|cx| match &mut main {
                Some((task, fut)) => poll_as(&self.state, task, fut.as_mut(), cx),
                None => Poll::Pending,
            });
            let run_started = poll_fn(|cx| {
                let mut started = self.started.borrow_mut();
                for i in 0..started.len() {
                    let task = started[i].task.clone();
                    if let Poll::Ready(out) = poll_as(&self.state, &task, started[i].fut.as_mut(), cx) {
                        return Poll::Ready((started.remove(i), out));
                    }
                }
                Poll::Pending
            });
            let at = |t: Option<Instant>| async move {
                match t {
                    Some(t) => tokio::time::sleep_until(t).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                out = run_main => {
                    if let Some((task, _)) = &main {
                        self.ended(task);
                    }
                    return Ok(End::Main(out));
                }
                (call, out) = run_started => self.finished(call, out)?,
                Some(item) = rx.recv() => self.arrived(item),
                _ = changed.notified() => {}
                _ = at(next_timer) => {}
                _ = at(deadline) => return Ok(End::Deadline),
                _ = &mut ctrl_c => return Ok(End::Interrupted),
            }
        }
    }

    /// The script's session was removed and its handlers have been told.
    fn primary_told(&self) -> bool {
        let s = self.state.borrow();
        let Some(calls) = &s.sched.primary_gone else { return false };
        !s.sched.jobs.iter().any(|j| calls.contains(&j.id)) && !self.started.borrow().iter().any(|c| calls.contains(&c.job))
    }

    fn ended(&self, task: &Rc<Task>) {
        let mut s = self.state.borrow_mut();
        s.sched.release(task);
        s.sched.live.retain(|t| t.id != task.id);
    }

    fn finished(&self, call: Started, out: mlua::Result<()>) -> Result<()> {
        self.ended(&call.task);
        if let Some(e) = &call.output {
            e.delivered();
        }
        match out {
            Err(e) if self.stopped().is_none() => report(&e, self.fail_fast.get()),
            _ => Ok(()),
        }
    }

    fn arrived(&self, item: Item) {
        let mut s = self.state.borrow_mut();
        match item {
            Item::Event(ev) => self.event(&mut s, Rc::new(ev)),
            Item::Output { exec, stderr, data } => {
                let Some(e) = s.execs.get(&exec).cloned() else { return };
                match if stderr { &e.stderr_cb } else { &e.stdout_cb } {
                    Some(f) => {
                        let f = f.clone();
                        s.sched.push(f, Call::Output { data, exec: e });
                    }
                    None => e.delivered(),
                }
            }
            Item::Request { server, req, reply } => {
                if let Some((f, _)) = s.listeners.get(&server) {
                    let f = f.clone();
                    s.sched.push(f, Call::Request { req, reply });
                }
            }
            Item::Lost(why) => {
                s.lost = Some(why);
                for t in &s.sched.live {
                    t.wake.notify_one();
                }
            }
        }
    }

    fn event(&self, s: &mut State, ev: Rc<Event>) {
        let seq = s.sched.next_seq;
        s.sched.next_seq += 1;
        for t in &s.sched.live {
            t.deliver(seq, &ev);
        }
        s.sched.log.push_back(Logged { seq, ev: ev.clone(), taken: Vec::new() });
        let keep = if s.sched.live.iter().any(|t| t.function.is_none()) { MAX_PENDING } else { KEPT_WHILE_LISTENING };
        while s.sched.log.len() > keep {
            s.sched.log.pop_front();
        }
        if !s.in_scope(&ev.id) {
            return;
        }
        let mut calls: Vec<(Function, Option<u64>)> = Vec::new();
        // A match also goes to its trigger's own function.
        if ev.kind == "output" || ev.kind == "files" {
            if let Some(id) = ev.fields.get("trigger").and_then(|t| t.as_u64()) {
                if let Some((f, once)) = s.trigger_fns.get(&id).cloned() {
                    if once {
                        s.trigger_fns.remove(&id);
                        s.file_watches.remove(&id);
                        s.triggers.lock().unwrap_or_else(std::sync::PoisonError::into_inner).retain(|t| t.id != id);
                    }
                    calls.push((f, (!once).then_some(id)));
                }
            }
        }
        calls.extend(s.handlers.iter().filter(|(k, _)| *k == "*" || *k == ev.kind).map(|(_, f)| (f.clone(), None)));
        let mut ids = Vec::new();
        for (f, trigger) in calls {
            let waiting = s.sched.jobs.iter().filter(|j| matches!(j.call, Call::Event { .. })).count();
            if waiting >= MAX_PENDING {
                if let Some(i) = s.sched.jobs.iter().position(|j| matches!(j.call, Call::Event { .. })) {
                    s.sched.jobs.remove(i);
                }
            }
            ids.push(s.sched.push(f, Call::Event { seq, ev: ev.clone(), trigger }));
        }
        if ev.kind == "removed" && s.session.as_deref() == Some(ev.id.as_str()) {
            s.sched.primary_gone = Some(ids);
        }
    }

    fn queue_due_timers(&self) {
        let now = Instant::now();
        let mut s = self.state.borrow_mut();
        let mut due = Vec::new();
        s.timers.retain_mut(|t| {
            if t.due > now {
                return true;
            }
            let again = match (&t.cron, t.every) {
                (Some(c), _) => until_next(c).map(|d| d.max(std::time::Duration::from_secs(1))),
                (None, every) => every,
            };
            due.push((t.id, t.f.clone(), again.is_some()));
            if let Some(d) = again {
                t.due = now + d;
            }
            again.is_some()
        });
        for (id, f, repeats) in due {
            let still = s.sched.timer_waits(id) || self.started.borrow().iter().any(|c| c.timer == Some(id));
            if !(repeats && still) {
                s.sched.push(f, Call::Timer { id, repeats });
            }
        }
    }

    /// Starts the first call whose function isn't running, if no Lua is.
    fn start_next(&self) {
        let mut s = self.state.borrow_mut();
        let s = &mut *s;
        if s.sched.baton.is_some() || s.sched.live.iter().any(|t| t.ready.get()) {
            return;
        }
        let Some(at) = s.sched.jobs.iter().position(|j| !s.sched.live.iter().any(|t| t.function == Some(address(&j.f)))) else { return };
        let Some(Job { id: job, f, call }) = s.sched.jobs.remove(at) else { return };
        // Taken away while the call waited (swarm.off, swarm.cancel).
        let gone = match &call {
            Call::Event { trigger: Some(t), .. } => !s.trigger_fns.contains_key(t),
            Call::Timer { id, repeats: true } => !s.timers.iter().any(|t| t.id == *id),
            _ => false,
        };
        if gone {
            s.sched.changed();
            return;
        }
        let function = address(&f);
        // API calls in a handler act on the event's session.
        let session = match &call {
            Call::Event { ev, .. } if !ev.id.is_empty() => Some(ev.id.clone()),
            _ => s.session.clone(),
        };
        let task = Task::new(s.sched.id(), Some(function), session);
        if let Call::Event { seq, .. } = &call {
            let since: VecDeque<_> =
                s.sched.log.iter().filter(|l| l.seq > *seq && !l.taken.contains(&Some(function))).map(|l| (l.seq, l.ev.clone())).collect();
            *task.inbox.borrow_mut() = since;
        }
        s.sched.baton = Some(task.id);
        s.sched.live.push(task.clone());
        let (timer, output) = match &call {
            Call::Timer { id, .. } => (Some(*id), None),
            Call::Output { exec, .. } => (None, Some(exec.clone())),
            Call::Event { .. } | Call::Request { .. } => (None, None),
        };
        let (lua, st) = (self.lua.clone(), self.state.clone());
        let fut: Running = Box::pin(async move {
            match call {
                Call::Event { ev, .. } => {
                    let table = event_table(&lua, &ev)?;
                    let ctx = ctx_table(&lua, &st, "event", Some((&ev.id, &ev.name)))?;
                    f.call_async::<()>((ctx, table)).await
                }
                Call::Timer { .. } => f.call_async::<()>(ctx_table(&lua, &st, "timer", None)?).await,
                Call::Output { data, .. } => f.call_async::<()>(lua.create_string(&data)?).await,
                Call::Request { req, reply } => {
                    let table = more::request_table(&lua, &req)?;
                    let out = match f.call_async::<mlua::Value>(table).await {
                        Ok(v) => more::reply_of(&lua, v),
                        Err(e) => Err(e),
                    };
                    let (answer, out) = match out {
                        Ok(r) => (r, Ok(())),
                        // The caller learns that it failed, not how.
                        Err(e) => (serve::Reply::text(500, "the script failed"), Err(e)),
                    };
                    let _ = reply.send(answer);
                    out
                }
            }
        });
        self.started.borrow_mut().push(Started { task, job, timer, output, fut });
    }
}

impl exec::Exec {
    /// A piece of output has been handed to its callback.
    fn delivered(&self) {
        self.undelivered.fetch_sub(1, Ordering::SeqCst);
        self.delivered.notify_waiters();
    }
}
