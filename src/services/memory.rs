//! Keeps the bot's memory use low between documents.

/// Blocks from this size on, such as decoded photos, go back to Linux as soon as they are freed.
/// Without a fixed value glibc raises it after the first large photo and then holds on to that
/// memory until a restart, on a server that has 512 MB in all.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
const RETURNED_FROM_BYTES: i32 = 128 * 1024;

/// Call once, before anything large is allocated. Does nothing on other systems.
pub fn return_large_blocks() {
    // SAFETY: only sets a number inside the allocator.
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        libc::mallopt(libc::M_MMAP_THRESHOLD, RETURNED_FROM_BYTES);
    }
}

#[cfg(all(test, target_os = "linux", target_env = "gnu"))]
mod tests {
    use super::*;

    /// Set in the process that has this test to itself.
    const ALONE: &str = "DOCBOT_TEST_ALONE";

    #[test]
    fn large_blocks_stay_apart_even_after_a_larger_one_was_freed() {
        // Like in the bot, the value has to be set before anything large is allocated. Other tests
        // in this process may already have left large free blocks behind.
        if std::env::var_os(ALONE).is_none() {
            let (_, module) = module_path!().split_once("::").unwrap();
            let name = format!("{module}::large_blocks_stay_apart_even_after_a_larger_one_was_freed");
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &name, "--nocapture"])
                .env(ALONE, "1")
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && text.contains("1 passed"), "{out:?}");
            return;
        }
        return_large_blocks();
        drop(std::hint::black_box(vec![1u8; 16 * 1024 * 1024]));
        let blocks: Vec<Vec<u8>> = (0..8).map(|_| vec![1u8; 1024 * 1024]).collect();
        // A block of its own, which Linux gets back when it is freed, starts right after the
        // 16-byte header of its first page. Blocks from the shared heap start anywhere.
        for block in &blocks {
            assert_eq!(block.as_ptr() as usize % 4096, 16);
        }
    }
}
