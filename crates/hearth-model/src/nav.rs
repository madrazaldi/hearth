//! Moving between buffers by when they were used: the most-recently-used
//! order (Ctrl+Tab) and back/forward history, like a browser's.

use crate::buffer::BufId;
use crate::state::App;

/// How long after one Ctrl+Tab another one keeps walking the same order,
/// rather than starting again from the top: holding Ctrl and tapping Tab.
const CYCLE_MS: i64 = 1500;
const KEEP: usize = 100;

#[derive(Debug, Default)]
pub(crate) struct Nav {
    /// Buffers by when they were last opened, newest first.
    mru: Vec<BufId>,
    back: Vec<BufId>,
    forward: Vec<BufId>,
    /// A Ctrl+Tab walk in progress: the order it walks, where it is, and when it last moved.
    cycle: Option<(Vec<BufId>, usize, i64)>,
    /// Opening from history or a walk: don't record it as a new step.
    moving: bool,
}

impl Nav {
    pub(crate) fn rekey(&mut self, conn: &str, old: &str, new: &str) {
        let lists = [&mut self.mru, &mut self.back, &mut self.forward];
        for id in lists.into_iter().flatten().filter(|id| id.conn == conn && id.key == old) {
            id.key = new.to_string();
        }
        self.cycle = None;
    }

    /// `id` was opened, `prev` was open before.
    pub(crate) fn opened(&mut self, prev: Option<BufId>, id: &BufId) {
        if self.moving {
            return;
        }
        self.cycle = None;
        self.mru.retain(|x| x != id);
        self.mru.insert(0, id.clone());
        self.mru.truncate(KEEP);
        if let Some(p) = prev.filter(|p| p != id) {
            self.back.push(p);
            if self.back.len() > KEEP {
                self.back.remove(0);
            }
            self.forward.clear();
        }
    }
}

impl App {
    fn open_quietly(&mut self, id: &BufId) {
        self.nav.moving = true;
        self.open(id);
        self.nav.moving = false;
    }

    /// Buffers by when they were last opened, newest first (only those still open).
    pub fn recent_buffers(&self) -> Vec<BufId> {
        self.nav.mru.iter().filter(|id| self.buffer(id).is_some()).cloned().collect()
    }

    /// Ctrl+Tab (`delta` 1) and Ctrl+Shift+Tab (-1): the next or previous buffer
    /// by recent use. Presses close together keep walking the same order, so
    /// tapping Tab twice reaches the buffer used before last.
    pub fn cycle_recent(&mut self, delta: i32) {
        let now = self.now();
        let (list, at) = match self.nav.cycle.take() {
            Some((list, at, when)) if now - when < CYCLE_MS => (list, at),
            _ => {
                let mut list = self.recent_buffers();
                // The open buffer is where the walk starts.
                if let Some(a) = self.active.clone() {
                    list.retain(|x| *x != a);
                    list.insert(0, a);
                }
                (list, 0)
            }
        };
        if list.len() < 2 {
            return;
        }
        let i = (at as i32 + delta).rem_euclid(list.len() as i32) as usize;
        let target = list[i].clone();
        self.open_quietly(&target);
        // As if only the last buffer of the walk was opened.
        if let Some(prev) = list.first().filter(|p| **p != target) {
            // One step per walk: later taps would push the same origin again.
            if self.nav.back.last() != Some(prev) {
                self.nav.back.push(prev.clone());
            }
            self.nav.forward.clear();
        }
        self.nav.mru = std::iter::once(target.clone()).chain(list.iter().filter(|x| **x != target).cloned()).collect();
        self.nav.cycle = Some((list, i, now));
    }

    pub fn can_go_back(&self) -> bool {
        self.nav.back.iter().any(|id| self.buffer(id).is_some())
    }

    pub fn can_go_forward(&self) -> bool {
        self.nav.forward.iter().any(|id| self.buffer(id).is_some())
    }

    /// Back to the buffer open before this one.
    pub fn go_back(&mut self) {
        self.travel(true);
    }

    pub fn go_forward(&mut self) {
        self.travel(false);
    }

    fn travel(&mut self, back: bool) {
        loop {
            let next = if back { self.nav.back.pop() } else { self.nav.forward.pop() };
            let Some(id) = next else { return };
            if self.buffer(&id).is_none() || self.active.as_ref() == Some(&id) {
                continue;
            }
            if let Some(cur) = self.active.clone() {
                if back {
                    self.nav.forward.push(cur);
                } else {
                    self.nav.back.push(cur);
                }
            }
            self.nav.cycle = None;
            self.open_quietly(&id);
            self.nav.mru.retain(|x| *x != id);
            self.nav.mru.insert(0, id);
            return;
        }
    }
}
