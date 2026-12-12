//! Platform allocator heap trimming to return freed memory pages to the OS
//! after releasing large responses or closing tabs.

/// Whether this platform has an explicit allocator purge hook.
///
/// Windows UCRT already returns freed large allocations via `VirtualFree` and decommits
/// small-object heap segments on drop, so scheduling a debounced trim timer is unnecessary there.
pub const HAS_HEAP_TRIM: bool = cfg!(any(
    target_os = "macos",
    all(target_os = "linux", target_env = "gnu")
));

/// Advises the platform C allocator to purge unused free-list pages back to the OS.
///
/// Safe to invoke from a background thread after dropping large allocations or
/// tree-sitter / syntax-highlighter buffers. No-op on platforms where [`HAS_HEAP_TRIM`] is false.
pub fn trim_heap() {
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
        }
        // SAFETY: Passing a null zone instructs libmalloc to relieve pressure across all
        // purgeable zones; a goal of 0 asks it to release as many unused pages as possible.
        unsafe {
            malloc_zone_pressure_relief(std::ptr::null_mut(), 0);
        }
    }

    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        unsafe extern "C" {
            fn malloc_trim(pad: usize) -> std::ffi::c_int;
        }
        // SAFETY: `malloc_trim(0)` is thread-safe in glibc and releases free top-of-heap
        // pages back to the kernel without leaving extra padding.
        unsafe {
            malloc_trim(0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::trim_heap;

    #[test]
    fn trim_heap_smoke_test() {
        let buf = vec![0u8; 256 * 1024];
        std::hint::black_box(&buf);
        drop(buf);
        trim_heap();
    }
}
