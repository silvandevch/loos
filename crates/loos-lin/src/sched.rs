//! Who can run, who waits for what, and when the next thing is due.
//!
//! A blocked thread is filed under what it waits for ([`Wait`]); a poller under every object it polls. Whoever changes an
//! object calls [`LinSystem::wake_on`] with it, so a write to one pipe costs the same whether ten threads sleep or a
//! thousand.
//!
//! Runnable threads stand in one queue ([`Queue`]) that all processors take from ([`LinSystem::take_ready`]), ordered by the
//! processor time they had. That is counted in *shares*: a process that is nice counts more for the same time, the one
//! whose window has the focus less. A thread that slept comes back at most [`CREDIT_NS`] ahead of the others, so whoever
//! mostly waits (for input, sound, the disk) is served at once, and nobody saves up time by sleeping.

use super::*;

/// How often blocked pollers are re-checked without a wake-up, for objects outside this layer.
const SWEEP_NS: u64 = 100_000_000;
/// How far ahead of the others a thread is that slept.
const CREDIT_NS: u64 = 6_000_000;
/// Differences below this do not matter: a processor rather goes on with what is in its caches.
const GRAIN_NS: u64 = 2_000_000;
/// The focused window's processes count as this much less nice.
const FRONT: i32 = 5;

/// What `ns` of processor time count for a process this nice: a quarter more for each step, as on Linux.
fn share(ns: u64, nice: i32) -> u64 {
    let step = |f: u64| (0..nice.unsigned_abs().min(24)).fold(1024u64, |w, _| w * f / 1000);
    ns.saturating_mul(if nice >= 0 { step(1250) } else { step(800) }.max(1)) / 1024
}

/// Runnable threads no processor has, by the shares they had; of equals the first to come.
#[derive(Default)]
pub(super) struct Queue {
    order: alloc::collections::BTreeSet<(u64, u64, Pid)>,
    came: u64,
    /// The shares of the thread taken last: what the others are compared with.
    clock: u64,
    /// How many of them are bound to some processors, and how many belong to the window with the focus.
    bound: usize,
    front: usize,
}

impl Thread {
    /// A runnable thread.
    pub(super) fn new(tid: Pid, pid: Pid, regs: Regs) -> Self {
        Thread { tid, pid, regs, state: TState::Runnable, cpu: None, poll_on: Vec::new(), sigmask: 0, pending: 0, infos: Vec::new(), altstack: (0, 0), clear_tid: 0, robust: 0, resume_deadline: None, saved_mask: None, in_call: None, restart: None, sleep_args: None, partial: 0, fx: fx_default(), fault: None, name: String::new(), seccomp: Seccomp::Off, no_new_privs: false, recent: Default::default(), cpu_ns: 0, shares: 0, queued: None, queued_front: false, last_cpu: None, affinity: u64::MAX }
    }
}

impl<F: LinFs> LinSystem<F> {
    pub(super) fn add_thread(&mut self, mut t: Thread) {
        let tid = t.tid;
        t.shares = self.ready.clock;
        self.threads.insert(tid, t);
        self.enqueue(tid);
    }

    /// Lets `tid` run on these processors only (`u64::MAX`: on any).
    pub(super) fn bind(&mut self, tid: Pid, affinity: u64) {
        let queued = self.threads.get(&tid).is_some_and(|t| t.queued.is_some());
        self.dequeue(tid);
        if let Some(t) = self.threads.get_mut(&tid) {
            t.affinity = affinity;
        }
        if queued {
            self.enqueue(tid);
        }
    }

    /// Puts a runnable thread that no processor has into the queue.
    pub(super) fn enqueue(&mut self, tid: Pid) {
        let Some(t) = self.threads.get_mut(&tid) else { return };
        if t.queued.is_some() || t.cpu.is_some() || t.state != TState::Runnable {
            return; // `give_back` does it when its processor is done with it
        }
        t.shares = t.shares.max(self.ready.clock.saturating_sub(CREDIT_NS));
        self.ready.came += 1;
        let place = (t.shares, self.ready.came);
        t.queued = Some(place);
        self.ready.bound += usize::from(t.affinity != u64::MAX);
        t.queued_front = self.procs.get(&t.pid).is_some_and(|p| p.front);
        self.ready.front += usize::from(t.queued_front);
        self.ready.order.insert((place.0, place.1, tid));
    }
    fn dequeue(&mut self, tid: Pid) {
        let Some(t) = self.threads.get_mut(&tid) else { return };
        if let Some((shares, came)) = t.queued.take() {
            self.ready.order.remove(&(shares, came, tid));
            self.ready.bound -= usize::from(t.affinity != u64::MAX);
            self.ready.front -= usize::from(t.queued_front);
        }
    }

    /// Takes a thread out of every table it is in.
    pub(super) fn remove_thread(&mut self, tid: Pid) -> Option<Thread> {
        self.dequeue(tid);
        let t = self.threads.remove(&tid)?;
        if let TState::Blocked { wait, .. } = t.state {
            self.unfile(tid, wait, &t.poll_on);
        }
        self.futex_sets.retain(|_, (id, _)| *id != tid);
        self.ntsync_waits.remove_thread(tid);
        self.drop_fifo_open(tid);
        Some(t)
    }

    fn unfile(&mut self, tid: Pid, wait: Wait, polled: &[Wait]) {
        for key in core::iter::once(&wait).chain(polled) {
            if let Some(list) = self.waiters.get_mut(key) {
                list.retain(|t| *t != tid);
                if list.is_empty() {
                    self.waiters.remove(key);
                }
            }
        }
    }

    /// Puts `tid` to sleep until `wait` happens (or, polling, any of `self.polled`).
    pub(super) fn block(&mut self, tid: Pid, wait: Wait, nr: u64, a: [u64; 6], deadline: Option<u64>, restart: bool) -> Sys {
        let mut polled = core::mem::take(&mut self.polled);
        if wait != Wait::Poll {
            polled.clear();
        }
        polled.sort_unstable();
        polled.dedup();
        if let Some(t) = self.threads.get_mut(&tid) {
            t.state = TState::Blocked { wait, restart: restart.then_some((nr, a)), deadline };
            for key in core::iter::once(&wait).chain(&polled) {
                self.waiters.entry(*key).or_default().push(tid);
            }
            t.poll_on = polled;
        }
        if let Some(d) = deadline {
            self.due_at(d);
        }
        if wait == Wait::Poll {
            self.due_at(self.poll_sweep_ns + SWEEP_NS);
        }
        Sys::Blocked
    }

    /// What `tid`, just put to sleep by a call made on behalf of another, waits for; it is awake again after this.
    pub(super) fn last_wait(&mut self, tid: Pid) -> Wait {
        let wait = self.threads.get(&tid).map_or(Wait::Sleep, |t| if let TState::Blocked { wait, .. } = t.state { wait } else { Wait::Sleep });
        self.unblock(tid);
        wait
    }

    /// Makes a blocked thread runnable. The caller has set its result.
    pub(super) fn resume(&mut self, tid: Pid) {
        self.unblock(tid);
        self.enqueue(tid);
    }

    fn unblock(&mut self, tid: Pid) {
        let Some(t) = self.threads.get_mut(&tid) else { return };
        let polled = core::mem::take(&mut t.poll_on);
        if let TState::Blocked { wait, .. } = core::mem::replace(&mut t.state, TState::Runnable) {
            self.unfile(tid, wait, &polled);
        }
    }

    /// Something about `key` changed: whoever waits for it, or polls it, looks again (in [`Self::drain`]).
    pub(super) fn wake_on(&mut self, key: Wait) {
        // A thread that waits for many things looks at all of them: once is enough.
        for tid in self.waiters.get(&key).into_iter().flatten() {
            if !self.wakeq.contains(tid) {
                self.wakeq.push_back(*tid);
            }
        }
    }

    pub(super) fn drain(&mut self) {
        loop {
            while let Some(tid) = self.wakeq.pop_front() {
                let Some(t) = self.threads.get_mut(&tid) else { continue };
                let TState::Blocked { restart, wait, deadline } = t.state.clone() else { continue };
                let parent = t.pid;
                if matches!(wait, Wait::Poll | Wait::Tty(_) | Wait::Signal) {
                    t.resume_deadline = deadline;
                }
                self.unblock(tid);
                match restart {
                    Some((nr, a)) => {
                        self.syscall_inner(tid, nr, a);
                    }
                    None => {
                        let child = if let Wait::VFork(c) = wait { self.procs.get(&parent).map_or(c, |p| self.pid_for(p, c)) } else { 0 };
                        if !matches!(wait, Wait::NtSync(_)) {
                            if let Some(t) = self.threads.get_mut(&tid) {
                                t.regs.rax = child.into();
                            }
                        }
                    }
                }
                // Still asleep if the call has nothing to return yet.
                if self.threads.get(&tid).is_some_and(|t| t.state == TState::Runnable) {
                    self.enqueue(tid);
                }
            }
            if self.deferred.is_empty() {
                break;
            }
            for (pid, tid, info) in core::mem::take(&mut self.deferred) {
                self.send_info(pid, tid, info);
            }
        }
    }

    // ---------------------------------------------------------------- processors

    /// The next runnable thread for processor `cpu`, which owns it until [`Self::give_back`].
    pub fn take_ready(&mut self, cpu: u8) -> Option<Pid> {
        loop {
            // The one with the least shares; among those that hardly had more, one that was here last.
            let may = |tid: &Pid| self.threads.get(tid).is_some_and(|t| t.affinity >> cpu & 1 != 0);
            let mut can = self.ready.order.iter().filter(|(.., tid)| may(tid));
            let first = *can.next()?;
            let near = can.take(8).take_while(|q| q.0 <= first.0 + GRAIN_NS);
            let (shares, _, tid) = *core::iter::once(&first).chain(near).find(|(.., tid)| self.threads[tid].last_cpu == Some(cpu)).unwrap_or(&first);
            self.dequeue(tid);
            self.ready.clock = self.ready.clock.max(shares);
            // A stopped process's threads queue up again when it continues.
            let Some(t) = self.threads.get_mut(&tid) else { continue };
            if self.procs.get(&t.pid).is_some_and(|p| !p.stopped) {
                (t.cpu, t.last_cpu) = (Some(cpu), Some(cpu));
                return Some(tid);
            }
        }
    }

    /// The processor is done with `tid` for now; still runnable, it queues up again.
    pub fn give_back(&mut self, tid: Pid) {
        if let Some(t) = self.threads.get_mut(&tid) {
            t.cpu = None;
            self.enqueue(tid);
        }
    }

    /// The thread had a processor for `ns`.
    pub fn charge(&mut self, tid: Pid, ns: u64) {
        let Some(t) = self.threads.get_mut(&tid) else { return };
        t.cpu_ns += ns;
        let Some(p) = self.procs.get_mut(&t.pid) else { return };
        p.cpu_ns += ns;
        t.shares += share(ns, p.nice - if p.front { FRONT } else { 0 });
    }

    /// Whether somebody who waits should have the processor `cpu` instead of `tid`: at the end of its time slice whoever had
    /// less; before that only the program with the focus, from another one.
    pub fn should_yield(&self, cpu: u8, tid: Pid, slice_over: bool) -> bool {
        if self.ready.order.is_empty() {
            return false;
        }
        let Some(t) = self.threads.get(&tid) else { return true };
        let mut ahead = self.ready.order.iter().take_while(|q| q.0 <= t.shares).filter_map(|q| self.threads.get(&q.2)).filter(|w| w.affinity >> cpu & 1 != 0);
        if slice_over {
            return ahead.next().is_some();
        }
        self.front_waits() && self.procs.get(&t.pid).is_some_and(|p| !p.front) && ahead.any(|w| w.queued_front)
    }
    /// Whether a thread of the program with the focus waits for a processor.
    pub fn front_waits(&self) -> bool {
        self.ready.front > 0
    }

    /// The window of process `pid` has the focus now: it and the processes it started go first.
    pub fn set_front(&mut self, pid: Option<Pid>) {
        if self.front == pid {
            return;
        }
        self.front = pid;
        let family: alloc::collections::BTreeSet<Pid> = self.procs.keys().copied().filter(|&q| {
            let line = core::iter::successors(Some(q), |q| self.procs.get(q).map(|p| p.ppid).filter(|p| *p != 0));
            pid.is_some_and(|f| line.take(16).any(|q| q == f))
        }).collect();
        for p in self.procs.values_mut() {
            p.front = family.contains(&p.pid);
        }
    }

    /// Threads that wait for a processor: how many can have any, and the processors (as bits) that others are bound to.
    pub fn waiting(&self) -> (usize, u32) {
        if self.ready.bound == 0 {
            return (self.ready.order.len(), 0);
        }
        let all = self.all_cpus();
        let (mut any, mut bound) = (0, 0);
        for t in self.ready.order.iter().filter_map(|q| self.threads.get(&q.2)) {
            if t.affinity & all == all { any += 1 } else { bound |= (t.affinity & all) as u32 }
        }
        (any, bound)
    }

    /// Whether the processor that owns `tid` may go on running it.
    pub fn may_run(&self, tid: Pid) -> bool {
        self.threads.get(&tid).is_some_and(|t| t.state == TState::Runnable && self.procs.get(&t.pid).is_some_and(|p| !p.stopped))
    }

    /// How many threads stand in the queue.
    pub fn ready_len(&self) -> usize {
        self.ready.order.len()
    }

    // ---------------------------------------------------------------- time

    pub(super) fn due_at(&mut self, ns: u64) {
        self.next_due = self.next_due.min(ns);
    }

    /// When [`Self::advance`] next has something to do (`u64::MAX`: never).
    pub fn next_due(&self) -> u64 {
        self.next_due
    }

    /// Earliest blocking deadline (ns) of any thread or timer, if one exists.
    pub fn next_deadline(&self) -> Option<u64> {
        let timers = self.timers.iter().filter(|t| t.next > self.now_ns).map(|t| t.next);
        let alarms = self.procs.values().flat_map(|p| p.alarms.values()).filter(|a| a.next != 0).map(|a| a.next);
        self.threads.values().filter_map(|t| if let TState::Blocked { deadline, .. } = &t.state { *deadline } else { None }).chain(timers).chain(alarms).min()
    }

    /// Moves the clock on and fires what became due.
    pub fn advance(&mut self, ns: u64) {
        let before = self.now_ns;
        self.now_ns += ns;
        let now = self.now_ns;
        if now / 1_000_000_000 != before / 1_000_000_000 {
            self.fs.set_now(self.epoch_base_s as i64 + (now / 1_000_000_000) as i64);
        }
        if self.has_gpu() {
            self.gpu_poll();
        }
        if now < self.next_due {
            return;
        }
        if now.saturating_sub(self.poll_sweep_ns) >= SWEEP_NS {
            self.poll_sweep_ns = now;
            self.wake_on(Wait::Poll);
            self.sweeps += 1;
        }
        // timerfds: their readers and pollers look again.
        for i in 0..self.timers.len() {
            if self.timers[i].next > before.min(self.timers_seen) && self.timers[i].next <= now {
                self.wake_on(Wait::Timer(i));
            }
        }
        self.timers_seen = now;
        self.fire_alarms();
        let due: Vec<(Pid, Wait)> = self
            .threads
            .values()
            .filter_map(|t| match &t.state {
                TState::Blocked { wait, deadline: Some(d), .. } if *d <= now => Some((t.tid, *wait)),
                _ => None,
            })
            .collect();
        for (tid, w) in due {
            match w {
                // Re-run: it now returns the count, or what poll reports at its deadline.
                Wait::Timer(_) | Wait::Poll | Wait::Tty(_) | Wait::Signal => {
                    self.wakeq.push_back(tid);
                    continue;
                }
                Wait::FutexSet(id) => drop(self.futex_sets.remove(&id)),
                Wait::NtSync(id) => self.ntsync_waits.remove(id),
                _ => {}
            }
            if let Some(t) = self.threads.get_mut(&tid) {
                t.regs.rax = match w {
                    Wait::Sleep => 0,
                    _ => -ETIMEDOUT as u64,
                };
            }
            self.resume(tid);
        }
        self.drain();
        // Recomputed last: what ran above may have gone back to sleep with a new deadline.
        let sweep = self.waiters.contains_key(&Wait::Poll).then_some(self.poll_sweep_ns + SWEEP_NS);
        self.next_due = self.next_deadline().into_iter().chain(sweep).chain(self.gpu_due()).min().unwrap_or(u64::MAX);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use loos_vfs::RamFs;

    /// `n` processes with one endless thread each, on a machine with `cpus` processors.
    fn system(n: u32, cpus: u32) -> LinSystem<RamFs> {
        let mut s = LinSystem::new(RamFs::new());
        s.cpus = cpus;
        for i in 0..n {
            let pid = 100 + i;
            let p = s.blank_process(pid);
            s.procs.insert(pid, Process { threads: vec![pid], ..p });
            s.add_thread(Thread::new(pid, pid, Regs::default()));
        }
        s
    }
    /// Lets the processors run for `rounds` slices of 4 ms and returns what each thread had, in slices.
    fn run(s: &mut LinSystem<RamFs>, cpus: u8, rounds: usize) -> BTreeMap<Pid, usize> {
        let mut had = BTreeMap::new();
        for _ in 0..rounds {
            let on: Vec<Pid> = (0..cpus).filter_map(|c| s.take_ready(c)).collect();
            for tid in on {
                *had.entry(tid).or_default() += 1;
                s.charge(tid, 4_000_000);
                s.give_back(tid);
            }
        }
        had
    }

    #[test]
    fn equals_get_the_same_and_nice_ones_less() {
        let mut s = system(5, 2);
        let had = run(&mut s, 2, 1000);
        assert!(had.values().all(|n| (390..=410).contains(n)), "{had:?}");
        let mut s = system(2, 1);
        s.procs.get_mut(&101).unwrap().nice = 10;
        let had = run(&mut s, 1, 1000);
        assert!((80..=140).contains(&had[&101]), "a ninth of the other's: {had:?}");
        // The focused window gets about three times as much as the rest, which still runs.
        let mut s = system(3, 1);
        s.set_front(Some(102));
        let had = run(&mut s, 1, 1000);
        assert!(had[&102] > 2 * had[&100] && had[&100] > 150 && had[&101] > 150, "{had:?}");
        s.set_front(None);
        assert!(s.procs.values().all(|p| !p.front));
    }

    #[test]
    fn who_slept_goes_first_but_saves_nothing_up() {
        let mut s = system(4, 1);
        let sleeper = s.take_ready(0).unwrap();
        s.threads.get_mut(&sleeper).unwrap().state = TState::Blocked { wait: Wait::Sleep, restart: None, deadline: None };
        s.give_back(sleeper);
        assert_eq!(run(&mut s, 1, 300).len(), 3, "it does not run");
        s.resume(sleeper);
        let running = s.threads.values().find(|t| t.tid != sleeper).unwrap().tid;
        assert!(s.should_yield(0, running, true) && !s.should_yield(0, running, false), "at the end of a slice");
        s.set_front(Some(sleeper));
        s.dequeue(sleeper);
        s.enqueue(sleeper);
        assert!(s.should_yield(0, running, false), "at once with the focus");
        s.set_front(None);
        assert_eq!(s.take_ready(0), Some(sleeper));
        s.charge(sleeper, 4_000_000);
        s.give_back(sleeper);
        let had = run(&mut s, 1, 40);
        assert!(had[&sleeper] <= 13, "{had:?}");
    }

    #[test]
    fn threads_stay_where_they_were_and_where_they_are_bound_to() {
        let mut s = system(4, 4);
        let on: Vec<Pid> = (0..4).map(|c| s.take_ready(c).unwrap()).collect();
        on.iter().for_each(|&t| s.charge(t, 1_000_000));
        on.iter().rev().for_each(|&t| s.give_back(t));
        assert_eq!((0..4).map(|c| s.take_ready(c).unwrap()).collect::<Vec<_>>(), on);
        on.iter().for_each(|&t| s.give_back(t));
        s.bind(on[0], 0b1000);
        assert_eq!(s.waiting(), (3, 0b1000));
        assert!((0..3).all(|c| s.take_ready(c).is_some_and(|t| t != on[0])));
        assert_eq!((s.take_ready(0), s.take_ready(3)), (None, Some(on[0])));
        assert_eq!(s.waiting(), (0, 0));
    }

    #[test]
    fn a_thread_that_ends_leaves_the_queue() {
        let mut s = system(3, 1);
        s.remove_thread(101);
        assert_eq!(s.ready_len(), 2);
        s.enqueue(100);
        assert_eq!(s.ready_len(), 2, "nobody stands in it twice");
    }
}
