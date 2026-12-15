//! How much memory the caches may use, depending on the computer.

use std::sync::OnceLock;

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// MuPDF's store: decoded images and fonts.
    pub store: usize,
    /// Display lists with the compressed images they refer to, per document.
    pub lists: u64,
    /// Pictures of pages on the graphics card.
    pub textures: usize,
}

const MB: u64 = 1 << 20;

#[repr(C)]
struct MemoryStatus {
    length: u32,
    load: u32,
    total_physical: u64,
    rest: [u64; 6],
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GlobalMemoryStatusEx(status: *mut MemoryStatus) -> i32;
}

/// A tenth of the installed memory, but not more than is useful.
pub fn limits() -> Limits {
    static LIMITS: OnceLock<Limits> = OnceLock::new();
    *LIMITS.get_or_init(|| {
        let mut status = MemoryStatus { length: 64, load: 0, total_physical: 0, rest: [0; 6] };
        let known = unsafe { GlobalMemoryStatusEx(&mut status) } != 0;
        let total = if known { status.total_physical } else { 8192 * MB };
        let cache = (total / 10).clamp(256 * MB, 900 * MB);
        Limits { store: (cache * 2 / 5) as usize, lists: cache * 3 / 10, textures: (cache * 3 / 10) as usize }
    })
}
