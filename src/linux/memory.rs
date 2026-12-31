//! Pages of memory of their own for the chat's text, kept out of swap and out of crash dumps.

/// `n` bytes (a multiple of a page), all zero. Null: there's no memory left.
pub fn pages(n: usize) -> *mut u8 {
    let p = unsafe { libc::mmap(std::ptr::null_mut(), n, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0) };
    if p == libc::MAP_FAILED {
        return std::ptr::null_mut();
    }
    unsafe { libc::madvise(p, n, libc::MADV_DONTDUMP) };
    p.cast()
}

/// SAFETY: `p` and `n` are from [`pages`], and nothing uses them afterwards.
pub unsafe fn give_back(p: *mut u8, n: usize) {
    unsafe { libc::munmap(p.cast(), n) };
}

/// Lock pages into RAM. A user may lock only so much: when that's reached, as much more is asked for as the system allows.
pub fn lock(p: *mut u8, n: usize) -> bool {
    unsafe {
        if libc::mlock(p.cast(), n) == 0 {
            return true;
        }
        let mut l: libc::rlimit = std::mem::zeroed();
        if libc::getrlimit(libc::RLIMIT_MEMLOCK, &mut l) != 0 || l.rlim_cur >= l.rlim_max {
            return false;
        }
        l.rlim_cur = l.rlim_max;
        libc::setrlimit(libc::RLIMIT_MEMLOCK, &l) == 0 && libc::mlock(p.cast(), n) == 0
    }
}
