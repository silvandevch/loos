//! NT synchronization primitives over Linux `/dev/ntsync`.
//!
//! Wine 10+ prefers the kernel's ntsync device over its wineserver for events, mutexes,
//! semaphores and multi-object waits. The ABI is fd-based: creating an object returns a
//! new descriptor, and `WAIT_ANY` / `WAIT_ALL` take an array of those descriptors.
//!
//! This module is the pure object model (no threads); [`crate::sys::LinSystem`] turns a
//! wait into a blocked thread and wakes it through the scheduler.

use alloc::collections::BTreeMap;
use crate::errno::{EINVAL, EOVERFLOW, EOWNERDEAD, EPERM};

/// `_IOW('N', 0x80, struct ntsync_sem_args)`.
pub const CREATE_SEM: u64 = 0x4008_4e80;
/// `_IOWR('N', 0x81, __u32)`.
pub const SEM_RELEASE: u64 = 0xc004_4e81;
/// `_IOWR('N', 0x82, struct ntsync_wait_args)`.
pub const WAIT_ANY: u64 = 0xc028_4e82;
/// `_IOWR('N', 0x83, struct ntsync_wait_args)`.
pub const WAIT_ALL: u64 = 0xc028_4e83;
/// `_IOW('N', 0x84, struct ntsync_mutex_args)`.
pub const CREATE_MUTEX: u64 = 0x4008_4e84;
/// `_IOWR('N', 0x85, struct ntsync_mutex_args)`.
pub const MUTEX_UNLOCK: u64 = 0xc008_4e85;
/// `_IOW('N', 0x86, __u32)`.
pub const MUTEX_KILL: u64 = 0x4004_4e86;
/// `_IOW('N', 0x87, struct ntsync_event_args)`.
pub const CREATE_EVENT: u64 = 0x4008_4e87;
/// `_IOR('N', 0x88, __u32)`.
pub const EVENT_SET: u64 = 0x8004_4e88;
/// `_IOR('N', 0x89, __u32)`.
pub const EVENT_RESET: u64 = 0x8004_4e89;
/// `_IOR('N', 0x8a, __u32)`.
pub const EVENT_PULSE: u64 = 0x8004_4e8a;
/// `_IOR('N', 0x8b, struct ntsync_sem_args)`.
pub const SEM_READ: u64 = 0x8008_4e8b;
/// `_IOR('N', 0x8c, struct ntsync_mutex_args)`.
pub const MUTEX_READ: u64 = 0x8008_4e8c;
/// `_IOR('N', 0x8d, struct ntsync_event_args)`.
pub const EVENT_READ: u64 = 0x8008_4e8d;

/// Most descriptors one wait may reference.
pub const MAX_WAIT: u32 = 64;
/// `NTSYNC_WAIT_REALTIME`: `timeout` is an absolute CLOCK_REALTIME value.
pub const WAIT_REALTIME: u32 = 1;

/// One kernel-side NT object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Object {
    /// Counting semaphore.
    Semaphore { count: u32, max: u32 },
    /// Mutex with an opaque owner id (Wine's thread id).
    Mutex { owner: u32, count: u32, dead: bool },
    /// Manual- or auto-reset event.
    Event { manual: bool, signaled: bool },
}

/// The ntsync device's object namespace.
pub struct NtSync {
    objects: BTreeMap<u32, Object>,
    next: u32,
}

impl Default for NtSync {
    fn default() -> Self {
        Self::new()
    }
}

impl NtSync {
    /// Empty namespace.
    pub fn new() -> Self {
        Self { objects: BTreeMap::new(), next: 1 }
    }

    fn alloc(&mut self, o: Object) -> u32 {
        let id = self.next;
        self.next = self.next.wrapping_add(1).max(1);
        self.objects.insert(id, o);
        id
    }

    /// `NTSYNC_IOC_CREATE_SEM`.
    pub fn create_sem(&mut self, count: u32, max: u32) -> Result<u32, i64> {
        if count > max {
            return Err(EINVAL);
        }
        Ok(self.alloc(Object::Semaphore { count, max }))
    }

    /// `NTSYNC_IOC_CREATE_MUTEX`. `owner` and `count` must both be zero or both nonzero.
    pub fn create_mutex(&mut self, owner: u32, count: u32) -> Result<u32, i64> {
        if (owner == 0) != (count == 0) {
            return Err(EINVAL);
        }
        Ok(self.alloc(Object::Mutex { owner, count, dead: false }))
    }

    /// `NTSYNC_IOC_CREATE_EVENT`.
    pub fn create_event(&mut self, manual: bool, signaled: bool) -> u32 {
        self.alloc(Object::Event { manual, signaled })
    }

    /// The object behind `id`, if it still exists.
    pub fn get(&self, id: u32) -> Option<&Object> {
        self.objects.get(&id)
    }

    /// Drop an object when its last descriptor closes.
    pub fn remove(&mut self, id: u32) -> bool {
        self.objects.remove(&id).is_some()
    }

    /// `NTSYNC_IOC_SEM_RELEASE`: add `count`, returning the previous count.
    pub fn sem_release(&mut self, id: u32, count: u32) -> Result<u32, i64> {
        match self.objects.get_mut(&id) {
            Some(Object::Semaphore { count: c, max }) => {
                let prev = *c;
                let sum = c.checked_add(count).ok_or(EOVERFLOW)?;
                if sum > *max {
                    return Err(EOVERFLOW);
                }
                *c = sum;
                Ok(prev)
            }
            _ => Err(EINVAL),
        }
    }

    /// `NTSYNC_IOC_SEM_READ`.
    pub fn sem_read(&self, id: u32) -> Option<(u32, u32)> {
        match self.get(id) {
            Some(Object::Semaphore { count, max }) => Some((*count, *max)),
            _ => None,
        }
    }

    /// `NTSYNC_IOC_MUTEX_UNLOCK`: release one recursion level, returning the previous count.
    pub fn mutex_unlock(&mut self, id: u32, owner: u32) -> Result<u32, i64> {
        if owner == 0 {
            return Err(EINVAL);
        }
        match self.objects.get_mut(&id) {
            Some(Object::Mutex { owner: o, count, .. }) => {
                if *o != owner {
                    return Err(EPERM);
                }
                let prev = *count;
                *count = count.saturating_sub(1);
                if *count == 0 {
                    *o = 0;
                }
                Ok(prev)
            }
            _ => Err(EINVAL),
        }
    }

    /// `NTSYNC_IOC_MUTEX_KILL`: mark the current owner as abandoned.
    pub fn mutex_kill(&mut self, id: u32, owner: u32) -> Result<(), i64> {
        if owner == 0 {
            return Err(EINVAL);
        }
        match self.objects.get_mut(&id) {
            Some(Object::Mutex { owner: o, count, dead }) => {
                if *o != owner {
                    return Err(EPERM);
                }
                *dead = true;
                *o = 0;
                *count = 0;
                Ok(())
            }
            _ => Err(EINVAL),
        }
    }

    /// `NTSYNC_IOC_MUTEX_READ`: (owner, count, owner-dead).
    pub fn mutex_read(&self, id: u32) -> Option<(u32, u32, bool)> {
        match self.get(id) {
            Some(Object::Mutex { owner, count, dead }) => Some((*owner, *count, *dead)),
            _ => None,
        }
    }

    /// `NTSYNC_IOC_EVENT_SET`: returns the previous state.
    pub fn event_set(&mut self, id: u32) -> Option<u32> {
        match self.objects.get_mut(&id) {
            Some(Object::Event { signaled, .. }) => Some(u32::from(core::mem::replace(signaled, true))),
            _ => None,
        }
    }

    /// `NTSYNC_IOC_EVENT_RESET`: returns the previous state.
    pub fn event_reset(&mut self, id: u32) -> Option<u32> {
        match self.objects.get_mut(&id) {
            Some(Object::Event { signaled, .. }) => Some(u32::from(core::mem::replace(signaled, false))),
            _ => None,
        }
    }

    /// `NTSYNC_IOC_EVENT_PULSE`: set, let waiters run, then reset; returns the previous state.
    pub fn event_pulse(&mut self, id: u32) -> Option<u32> {
        match self.objects.get_mut(&id) {
            Some(Object::Event { signaled, .. }) => {
                let prev = *signaled;
                *signaled = true;
                // The caller wakes waiters between set and reset (see `LinSystem::ntsync_wake`),
                // then calls `event_pulse_finish`.
                Some(u32::from(prev))
            }
            _ => None,
        }
    }

    /// Second half of PULSE: clear the event after waiters were considered.
    pub fn event_pulse_finish(&mut self, id: u32) {
        if let Some(Object::Event { signaled, .. }) = self.objects.get_mut(&id) {
            *signaled = false;
        }
    }

    /// `NTSYNC_IOC_EVENT_READ`.
    pub fn event_read(&self, id: u32) -> Option<(u32, u32)> {
        match self.get(id) {
            Some(Object::Event { manual, signaled }) => Some((u32::from(*manual), u32::from(*signaled))),
            _ => None,
        }
    }

    /// Whether `id` can be waited on by `owner` right now.
    pub fn signaled(&self, id: u32, owner: u32) -> bool {
        match self.get(id) {
            Some(Object::Semaphore { count, .. }) => *count > 0,
            Some(Object::Mutex { owner: o, count, .. }) => (*o == 0 || *o == owner) && *count < u32::MAX,
            Some(Object::Event { signaled, .. }) => *signaled,
            None => false,
        }
    }

    /// Take one object for `owner`; `Some(dead)` if an abandoned mutex was acquired.
    fn acquire_one(&mut self, id: u32, owner: u32) -> Option<bool> {
        match self.objects.get_mut(&id)? {
            Object::Semaphore { count, .. } if *count > 0 => {
                *count -= 1;
                Some(false)
            }
            Object::Mutex { owner: o, count, dead } if (*o == 0 || *o == owner) && *count < u32::MAX => {
                let was_dead = *dead;
                *dead = false;
                *o = owner;
                *count += 1;
                Some(was_dead)
            }
            Object::Event { manual, signaled } if *signaled => {
                if !*manual {
                    *signaled = false;
                }
                Some(false)
            }
            _ => None,
        }
    }

    /// `WAIT_ANY`: acquire the first ready object, returning its index and the abandoned flag.
    pub fn acquire_any(&mut self, ids: &[u32], owner: u32) -> Option<(usize, bool)> {
        for (i, &id) in ids.iter().enumerate() {
            if self.signaled(id, owner) {
                if let Some(dead) = self.acquire_one(id, owner) {
                    return Some((i, dead));
                }
            }
        }
        None
    }

    /// `WAIT_ALL`: acquire every object only when all are ready.
    pub fn acquire_all(&mut self, ids: &[u32], owner: u32) -> Option<(usize, bool)> {
        if ids.is_empty() || !ids.iter().all(|&id| self.signaled(id, owner)) {
            return None;
        }
        let mut dead = false;
        for &id in ids {
            match self.acquire_one(id, owner) {
                Some(d) => dead |= d,
                None => return None,
            }
        }
        Some((0, dead))
    }

    /// Whether a waiting thread can now make progress.
    pub fn ready(&self, ids: &[u32], alert: Option<u32>, all: bool, owner: u32) -> bool {
        if all {
            ids.iter().all(|&id| self.signaled(id, owner)) || alert.is_some_and(|a| self.signaled(a, owner))
        } else {
            ids.iter().any(|&id| self.signaled(id, owner)) || alert.is_some_and(|a| self.signaled(a, owner))
        }
    }

    /// Number of live objects (tests and diagnostics).
    pub fn len(&self) -> usize {
        self.objects.len()
    }
}

/// Status when a wait acquired an abandoned mutex.
pub const OWNER_DEAD: i64 = EOWNERDEAD;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semaphore_signal_and_wait() {
        let mut n = NtSync::new();
        let s = n.create_sem(0, 2).unwrap();
        assert!(!n.signaled(s, 1));
        n.sem_release(s, 1).unwrap();
        assert!(n.signaled(s, 1));
        assert_eq!(n.acquire_any(&[s], 1), Some((0, false)));
        assert_eq!(n.sem_read(s), Some((0, 2)));
        assert_eq!(n.sem_release(s, 3), Err(EOVERFLOW));
    }

    #[test]
    fn mutex_respects_owner_and_reports_abandoned() {
        let mut n = NtSync::new();
        let m = n.create_mutex(0, 0).unwrap();
        assert_eq!(n.acquire_any(&[m], 7), Some((0, false)));
        assert!(!n.signaled(m, 8));
        assert_eq!(n.acquire_any(&[m], 8), None);
        assert_eq!(n.mutex_unlock(m, 8), Err(EPERM));
        assert_eq!(n.mutex_unlock(m, 7), Ok(1));
        assert!(n.signaled(m, 8));
        assert_eq!(n.acquire_any(&[m], 8), Some((0, false)));
        n.mutex_kill(m, 8).unwrap();
        assert_eq!(n.acquire_any(&[m], 9), Some((0, true)));
    }

    #[test]
    fn event_modes_and_wait_all() {
        let mut n = NtSync::new();
        let e = n.create_event(false, true);
        let s = n.create_sem(1, 1).unwrap();
        assert!(n.acquire_all(&[e, s], 1).is_some());
        assert!(!n.signaled(e, 1), "auto-reset event consumed");
        assert!(!n.signaled(s, 1));
        n.event_set(e);
        assert!(!n.ready(&[e, s], None, true, 1), "all needs every object");
        n.sem_release(s, 1).unwrap();
        assert!(n.ready(&[e, s], None, true, 1));
        n.event_pulse(e);
        n.event_pulse_finish(e);
        assert_eq!(n.event_read(e).unwrap().1, 0);
    }
}
