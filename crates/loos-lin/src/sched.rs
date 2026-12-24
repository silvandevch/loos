//! Who can run, who waits for what, and when the next thing is due.
//!
//! A blocked thread is filed under what it waits for ([`Wait`]); a poller under every object it polls. Whoever changes an
//! object calls [`LinSystem::wake_on`] with it, so a write to one pipe costs the same whether ten threads sleep or a
//! thousand. Runnable threads stand in one queue that all processors take from ([`LinSystem::take_ready`]).

use super::*;

/// How often blocked pollers are re-checked without a wake-up, for objects outside this layer.
const SWEEP_NS: u64 = 100_000_000;

impl Thread {
    /// A runnable thread.
    pub(super) fn new(tid: Pid, pid: Pid, regs: Regs) -> Self {
        Thread { tid, pid, regs, state: TState::Runnable, cpu: None, poll_on: Vec::new(), sigmask: 0, pending: 0, infos: Vec::new(), altstack: (0, 0), clear_tid: 0, robust: 0, resume_deadline: None, saved_mask: None, in_call: None, restart: None, sleep_args: None, partial: 0, fx: fx_default(), fault: None, name: String::new(), recent: Default::default(), cpu_ns: 0 }
    }
}

impl<F: LinFs> LinSystem<F> {
    pub(super) fn add_thread(&mut self, t: Thread) {
        self.ready.push_back(t.tid);
        self.threads.insert(t.tid, t);
    }

    /// Takes a thread out of every table it is in.
    pub(super) fn remove_thread(&mut self, tid: Pid) -> Option<Thread> {
        let t = self.threads.remove(&tid)?;
        if let TState::Blocked { wait, .. } = t.state {
            self.unfile(tid, wait, &t.poll_on);
        }
        self.futex_sets.retain(|_, (id, _)| *id != tid);
        self.ntsync_waits.retain(|_, w| w.tid != tid);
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
        self.ready.push_back(tid);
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
        if let Some(list) = self.waiters.get(&key) {
            self.wakeq.extend(list);
        }
    }

    pub(super) fn drain(&mut self) {
        loop {
            while let Some(tid) = self.wakeq.pop_front() {
                let Some(t) = self.threads.get_mut(&tid) else { continue };
                let TState::Blocked { restart, wait, deadline } = t.state.clone() else { continue };
                if matches!(wait, Wait::Poll | Wait::Tty(_) | Wait::Signal) {
                    t.resume_deadline = deadline;
                }
                self.unblock(tid);
                match restart {
                    Some((nr, a)) => {
                        self.syscall_inner(tid, nr, a);
                    }
                    None => {
                        if !matches!(wait, Wait::NtSync(_)) {
                            if let Some(t) = self.threads.get_mut(&tid) {
                                t.regs.rax = if let Wait::VFork(c) = wait { u64::from(c) } else { 0 };
                            }
                        }
                    }
                }
                // Still asleep if the call has nothing to return yet.
                if self.threads.get(&tid).is_some_and(|t| t.state == TState::Runnable) {
                    self.ready.push_back(tid);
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
        while let Some(tid) = self.ready.pop_front() {
            let Some(t) = self.threads.get_mut(&tid) else { continue };
            // A stopped process's threads queue up again when it continues.
            if t.state == TState::Runnable && t.cpu.is_none() && self.procs.get(&t.pid).is_some_and(|p| !p.stopped) {
                t.cpu = Some(cpu);
                return Some(tid);
            }
        }
        None
    }

    /// The processor is done with `tid` for now; still runnable, it goes to the end of the queue.
    pub fn give_back(&mut self, tid: Pid) {
        if let Some(t) = self.threads.get_mut(&tid) {
            t.cpu = None;
            if t.state == TState::Runnable {
                self.ready.push_back(tid);
            }
        }
    }

    /// Whether the processor that owns `tid` may go on running it.
    pub fn may_run(&self, tid: Pid) -> bool {
        self.threads.get(&tid).is_some_and(|t| t.state == TState::Runnable && self.procs.get(&t.pid).is_some_and(|p| !p.stopped))
    }

    /// How many threads stand in the queue (some may be out of date).
    pub fn ready_len(&self) -> usize {
        self.ready.len()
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
                Wait::NtSync(id) => drop(self.ntsync_waits.remove(&id)),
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
        self.next_due = self.next_deadline().into_iter().chain(sweep).min().unwrap_or(u64::MAX);
    }
}
