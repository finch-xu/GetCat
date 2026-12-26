//! Shared accounting for retained protocol histories on the GPUI thread.

use std::cell::Cell;
use std::rc::Rc;

#[derive(Clone)]
pub(super) struct ProtocolPool {
    used: Rc<Cell<usize>>,
    limit: usize,
}

impl gpui_kit::Global for ProtocolPool {}

impl Default for ProtocolPool {
    fn default() -> Self {
        Self::new(256 * 1024 * 1024)
    }
}

impl ProtocolPool {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            used: Rc::default(),
            limit,
        }
    }

    pub(super) fn budget(&self) -> BufferBudget {
        BufferBudget {
            pool: self.clone(),
            bytes: 0,
            omitted: 0,
        }
    }
}

#[derive(Default)]
pub(super) struct BufferBudget {
    pool: ProtocolPool,
    bytes: usize,
    pub(super) omitted: usize,
}

impl BufferBudget {
    pub(super) fn clear(&mut self) {
        self.pool.used.set(self.pool.used.get() - self.bytes);
        self.bytes = 0;
        self.omitted = 0;
    }

    /// Charge the new item and return the prefix to evict. An item that cannot
    /// fit even by itself leaves existing history and selection untouched.
    pub(super) fn admit<T>(
        &mut self,
        history: &[T],
        incoming: &T,
        max_count: usize,
        max_bytes: usize,
        size: impl Fn(&T) -> usize,
    ) -> Option<usize> {
        let others = self.pool.used.get() - self.bytes;
        let available = max_bytes.min(self.pool.limit - others);
        let incoming_bytes = size(incoming);
        if incoming_bytes > available {
            self.omitted = self.omitted.saturating_add(1);
            return None;
        }

        // Evict in batches at the count limit to amortize shifting the Vec.
        let min_cut = if history.len() >= max_count {
            (max_count / 10).max(1)
        } else {
            0
        };
        let mut retained = self.bytes;
        let mut cut = 0;
        for item in history {
            if cut >= min_cut && retained <= available - incoming_bytes {
                break;
            }
            retained = retained.saturating_sub(size(item));
            cut += 1;
        }
        self.bytes = retained + incoming_bytes;
        self.pool.used.set(others + self.bytes);
        self.omitted = self.omitted.saturating_add(cut);
        Some(cut)
    }
}

impl Drop for BufferBudget {
    fn drop(&mut self) {
        self.clear();
    }
}
