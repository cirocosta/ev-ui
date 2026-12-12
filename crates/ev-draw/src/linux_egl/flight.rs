//! Two in-flight slots in submission order. Slots are released only after
//! the front fence is known complete; no allocation and no clock here.

pub(super) const CAPACITY: usize = 2;

pub(super) struct Queue<T> {
    slots: [Option<T>; CAPACITY],
    head: usize,
    len: usize,
}

impl<T> Default for Queue<T> {
    fn default() -> Self {
        Self {
            slots: [const { None }; CAPACITY],
            head: 0,
            len: 0,
        }
    }
}

impl<T> Queue<T> {
    pub(super) fn next_slot(&self) -> Option<usize> {
        (self.len < CAPACITY).then(|| (self.head + self.len) % CAPACITY)
    }

    pub(super) fn push(&mut self, value: T) {
        let slot = self.next_slot().expect("submitted only to a free slot");
        self.slots[slot] = Some(value);
        self.len += 1;
    }

    pub(super) fn front(&self) -> Option<&T> {
        self.slots[self.head].as_ref()
    }

    pub(super) fn pop(&mut self) -> Option<T> {
        let value = self.slots[self.head].take()?;
        self.head = (self.head + 1) % CAPACITY;
        self.len -= 1;
        Some(value)
    }

    pub(super) fn len(&self) -> usize {
        self.len
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saturation_does_not_reuse_either_slot_until_front_retires() {
        let mut q = Queue::default();
        assert_eq!(q.next_slot(), Some(0));
        q.push(1);
        assert_eq!(q.next_slot(), Some(1));
        q.push(2);
        assert_eq!(q.next_slot(), None);
        assert_eq!(q.front(), Some(&1));
        assert_eq!(q.pop(), Some(1));
        assert_eq!(q.next_slot(), Some(0));
        q.push(3);
        assert_eq!(q.next_slot(), None);
        assert_eq!(q.pop(), Some(2));
        assert_eq!(q.pop(), Some(3));
        assert_eq!(q.pop(), None);
    }
}
