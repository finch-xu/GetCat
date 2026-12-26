//! Shared accounting for retained protocol histories on the GPUI thread.

use std::cell::Cell;
use std::rc::Rc;

// Repeatedly freeing large histories can leave hundreds of MiB in allocator
// arenas. Keep small messages zero-copy and release large ones directly to the OS.
const MAP_THRESHOLD: usize = 128 * 1024;

pub(super) fn history_bytes(data: Vec<u8>) -> bytes::Bytes {
    if data.len() >= MAP_THRESHOLD
        && let Ok(mut map) = memmap2::MmapMut::map_anon(data.len())
    {
        map.copy_from_slice(&data);
        return bytes::Bytes::from_owner(map);
    }
    data.into()
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub(crate) struct HistoryText(bytes::Bytes);

impl From<String> for HistoryText {
    fn from(value: String) -> Self {
        Self(history_bytes(value.into_bytes()))
    }
}

impl AsRef<[u8]> for HistoryText {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl std::ops::Deref for HistoryText {
    type Target = str;

    fn deref(&self) -> &str {
        std::str::from_utf8(&self.0).expect("history text is constructed from a String")
    }
}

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

// The incoming and retained representations must charge exactly the same bytes.
pub(super) trait HistoryItem {
    fn retained_bytes(&self) -> usize;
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
    pub(super) fn admit(
        &mut self,
        history: &[impl HistoryItem],
        incoming: &impl HistoryItem,
        max_count: usize,
        max_bytes: usize,
    ) -> Option<usize> {
        let others = self.pool.used.get() - self.bytes;
        let available = max_bytes.min(self.pool.limit - others);
        let incoming_bytes = incoming.retained_bytes();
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
            retained = retained.saturating_sub(item.retained_bytes());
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retain_large_buffers_outside_the_heap_and_reuse_small_ones() {
        let small = vec![42; MAP_THRESHOLD - 1];
        let ptr = small.as_ptr();
        assert_eq!(history_bytes(small).as_ptr(), ptr);
        let large = vec![23; MAP_THRESHOLD];
        let ptr = large.as_ptr();
        let stored = history_bytes(large);
        assert_ne!(stored.as_ptr(), ptr);
        assert!(stored.iter().all(|&b| b == 23));
        let text = "猫".repeat(MAP_THRESHOLD);
        let stored = HistoryText::from(text.clone());
        assert_eq!(&*stored, text);
    }
}
