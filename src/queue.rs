use rand::{Rng, seq::SliceRandom};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Repeat {
    #[default]
    Off,
    All,
    One,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Queue {
    pub ids: Vec<i64>,
    pub current: Option<usize>,
    pub shuffle: bool,
    pub repeat: Repeat,
    history: Vec<usize>,
    remaining: Vec<usize>,
    /// How many entries at the top (the end) of `remaining` were asked for with "play next";
    /// a shuffled `enqueue` goes under them.
    #[serde(default)]
    pinned: usize,
}

impl Queue {
    pub fn current_id(&self) -> Option<i64> {
        self.current.and_then(|i| self.ids.get(i).copied())
    }

    pub fn start(&mut self, ids: Vec<i64>, index: usize) -> Option<i64> {
        self.ids = ids;
        self.current = (index < self.ids.len()).then_some(index);
        self.history.clear();
        self.reset_shuffle();
        self.current_id()
    }

    pub fn select(&mut self, index: usize) -> Option<i64> {
        if index >= self.ids.len() {
            return None;
        }
        if let Some(current) = self.current {
            self.remember(current);
        }
        self.current = Some(index);
        self.take(index);
        self.current_id()
    }

    pub fn enqueue(&mut self, id: i64) {
        let below = self.remaining.len().saturating_sub(self.pinned);
        let at = rand::rng().random_range(0..=below);
        self.remaining.insert(at, self.ids.len());
        self.ids.push(id);
    }

    /// Puts `ids`, in this order, right after the current track, shuffled or not.
    pub fn play_next(&mut self, ids: &[i64]) {
        let at = self.current.map_or(0, |current| current + 1);
        let count = ids.len();
        self.renumber(|i| if i >= at { i + count } else { i });
        self.ids.splice(at..at, ids.iter().copied());
        // shuffle takes from the end, so the first asked for goes last
        self.remaining.extend((at..at + count).rev());
        self.pinned += count;
    }

    /// Takes out the entry at `index` and says whether it was the current one. In that case
    /// the queue has already moved on as Next would (nothing is current when nothing
    /// follows), so the caller plays what is current now, or stops.
    pub fn remove(&mut self, index: usize) -> bool {
        if index >= self.ids.len() {
            return false;
        }
        let was_current = self.current == Some(index);
        if was_current && (self.advance(false).is_none() || self.current == Some(index)) {
            self.current = None;
        }
        self.take(index);
        self.history.retain(|i| *i != index);
        self.ids.remove(index);
        self.renumber(|i| if i > index { i - 1 } else { i });
        was_current
    }

    /// Moves the entry at `from` so that it ends up at `to`. The current track stays current,
    /// and what shuffle has played and still has to play does not change.
    pub fn move_to(&mut self, from: usize, to: usize) {
        if from >= self.ids.len() || to >= self.ids.len() || from == to {
            return;
        }
        let id = self.ids.remove(from);
        self.ids.insert(to, id);
        self.renumber(|i| {
            if i == from {
                to
            } else if from < i && i <= to {
                i - 1
            } else if to <= i && i < from {
                i + 1
            } else {
                i
            }
        });
    }

    /// Follows the entries to their new places in `ids`.
    fn renumber(&mut self, new: impl Fn(usize) -> usize) {
        self.current = self.current.map(&new);
        for i in self.history.iter_mut().chain(&mut self.remaining) {
            *i = new(*i);
        }
    }

    /// Takes `index` out of what shuffle still has to play.
    fn take(&mut self, index: usize) {
        if let Some(at) = self.remaining.iter().position(|i| *i == index) {
            if at >= self.remaining.len().saturating_sub(self.pinned) {
                self.pinned = self.pinned.saturating_sub(1);
            }
            self.remaining.remove(at);
        }
    }

    pub fn set_shuffle(&mut self, value: bool) {
        self.shuffle = value;
        self.history.clear();
        self.reset_shuffle();
    }

    fn remember(&mut self, index: usize) {
        if self.history.len() >= 1000 {
            self.history.remove(0);
        }
        self.history.push(index);
    }

    fn reset_shuffle(&mut self) {
        self.remaining = (0..self.ids.len())
            .filter(|i| Some(*i) != self.current)
            .collect();
        self.remaining.shuffle(&mut rand::rng());
        self.pinned = 0;
    }

    pub fn advance(&mut self, automatic: bool) -> Option<i64> {
        if self.ids.is_empty() {
            return None;
        }
        if automatic && self.repeat == Repeat::One {
            return self.current_id();
        }
        let next = if self.current.is_none() {
            0
        } else if self.shuffle {
            if self.remaining.is_empty() {
                if self.repeat == Repeat::Off {
                    return None;
                }
                self.reset_shuffle();
            }
            self.remaining.last().copied().or(self.current)?
        } else {
            let next = self.current.unwrap() + 1;
            if next < self.ids.len() {
                next
            } else if self.repeat != Repeat::Off {
                0
            } else {
                return None;
            }
        };
        if let Some(current) = self.current {
            self.remember(current);
        }
        self.current = Some(next);
        self.take(next);
        self.current_id()
    }

    /// The track a natural end of the current one would move to, if that is already settled.
    /// Repeat-one and a shuffle that is about to reshuffle are not, so they give `None`.
    pub fn peek_next(&self) -> Option<i64> {
        if self.repeat == Repeat::One {
            return None;
        }
        let index = match (self.current, self.shuffle) {
            (None, _) => 0,
            (Some(_), true) => *self.remaining.last()?,
            (Some(current), false) if current + 1 < self.ids.len() => current + 1,
            (Some(_), false) if self.repeat == Repeat::All => 0,
            (Some(_), false) => return None,
        };
        self.ids.get(index).copied()
    }

    pub fn previous(&mut self) -> Option<i64> {
        let next = if self.shuffle {
            self.history.pop()?
        } else {
            self.current?.checked_sub(1)?
        };
        self.current = Some(next);
        self.current_id()
    }

    pub fn retain(&mut self, mut exists: impl FnMut(i64) -> bool) {
        let current = self.current_id();
        let old_len = self.ids.len();
        self.ids.retain(|id| exists(*id));
        if self.ids.len() == old_len {
            return;
        }
        self.current = current.and_then(|id| self.ids.iter().position(|v| *v == id));
        self.history.clear();
        self.reset_shuffle();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn shuffle_visits_each_track_once_then_stops() {
        let mut q = Queue::default();
        q.set_shuffle(true);
        q.start((0..30).collect(), 7);
        let mut seen = HashSet::from([7]);
        while let Some(id) = q.advance(true) {
            assert!(seen.insert(id));
        }
        assert_eq!(seen.len(), 30);
    }

    #[test]
    fn peek_next_matches_what_advance_picks() {
        let mut q = Queue::default();
        q.start(vec![10, 20, 30], 1);
        assert_eq!(q.peek_next(), Some(30));
        assert_eq!(q.advance(true), Some(30));
        assert_eq!(q.peek_next(), None);
        q.repeat = Repeat::All;
        assert_eq!(q.peek_next(), Some(10));
        q.repeat = Repeat::One;
        assert_eq!(q.peek_next(), None);
        q.repeat = Repeat::Off;
        q.set_shuffle(true);
        q.start(vec![1, 2, 3, 4], 0);
        q.set_shuffle(true);
        while let Some(next) = q.peek_next() {
            assert_eq!(q.advance(true), Some(next));
        }
    }

    #[test]
    fn repeat_one_applies_to_eof_but_next_still_advances() {
        let mut q = Queue::default();
        q.start(vec![10, 20], 0);
        q.repeat = Repeat::One;
        assert_eq!(q.advance(true), Some(10));
        assert_eq!(q.advance(false), Some(20));
        assert_eq!(q.advance(false), Some(10));
    }

    #[test]
    fn previous_follows_shuffle_history_and_removal_keeps_current_identity() {
        let mut q = Queue::default();
        q.set_shuffle(true);
        q.start(vec![1, 2, 3, 4], 2);
        let next = q.advance(false).unwrap();
        assert_ne!(next, 3);
        assert_eq!(q.previous(), Some(3));
        q.retain(|id| id != 1);
        assert_eq!(q.current_id(), Some(3));
        q.retain(|_| false);
        assert_eq!(q.advance(false), None);
    }

    fn rest(mut q: Queue) -> Vec<i64> {
        std::iter::from_fn(|| q.advance(true)).collect()
    }

    #[test]
    fn play_next_comes_first_shuffled_or_not() {
        let mut q = Queue::default();
        q.start(vec![1, 2, 3], 0);
        q.play_next(&[7, 8]);
        assert_eq!(q.ids, [1, 7, 8, 2, 3]);
        assert_eq!(rest(q), [7, 8, 2, 3]);

        for _ in 0..50 {
            let mut q = Queue::default();
            q.set_shuffle(true);
            q.start((0..10).collect(), 4);
            q.advance(false);
            q.play_next(&[70, 80]);
            q.enqueue(90);
            assert_eq!(q.peek_next(), Some(70));
            let order = rest(q);
            assert_eq!(order[..2], [70, 80]);
            assert_eq!(order.len(), 11);
        }

        let mut q = Queue::default();
        q.set_shuffle(true);
        q.play_next(&[5, 6]);
        assert_eq!(rest(q), [5, 6]);
    }

    #[test]
    fn remove_and_move_keep_the_current_track_and_the_shuffle() {
        let mut q = Queue::default();
        q.start(vec![10, 20, 30, 40], 1);
        q.move_to(1, 3);
        assert_eq!(q.ids, [10, 30, 40, 20]);
        assert_eq!(q.current_id(), Some(20));
        q.move_to(2, 0);
        assert_eq!(q.ids, [40, 10, 30, 20]);
        assert_eq!(q.current_id(), Some(20));
        assert!(!q.remove(0));
        assert_eq!(q.current_id(), Some(20));
        q.select(0);
        assert!(q.remove(0));
        assert_eq!(q.current_id(), Some(30));
        q.select(1);
        assert!(q.remove(1), "nothing follows the last one");
        assert_eq!(q.current_id(), None);

        let mut q = Queue::default();
        q.set_shuffle(true);
        q.start((0..20).collect(), 3);
        for _ in 0..5 {
            q.advance(false);
        }
        let (current, order) = (q.current_id(), rest(q.clone()));
        for (from, to) in [(0, 19), (19, 2), (7, 8), (11, 1)] {
            q.move_to(from, to);
        }
        assert_eq!(q.current_id(), current);
        assert_eq!(rest(q.clone()), order);

        let gone = order[2];
        let index = q.ids.iter().position(|id| *id == gone).unwrap();
        assert!(!q.remove(index));
        let kept: Vec<i64> = order.into_iter().filter(|id| *id != gone).collect();
        assert_eq!(rest(q.clone()), kept);

        let index = q.current.unwrap();
        assert!(q.remove(index));
        assert_eq!(q.current_id(), Some(kept[0]));
        assert!(q.previous().is_some_and(|id| Some(id) != current));
    }

    #[test]
    fn the_song_lined_up_next_follows_a_drag_or_a_removal() {
        let mut q = Queue::default();
        q.start(vec![1, 2, 3, 4], 0);
        assert_eq!(q.peek_next(), Some(2));
        q.move_to(3, 1);
        assert_eq!(q.peek_next(), Some(4));
        q.move_to(1, 3);
        assert_eq!(q.peek_next(), Some(2));
        assert!(!q.remove(1));
        assert_eq!(q.peek_next(), Some(3));
    }
}
