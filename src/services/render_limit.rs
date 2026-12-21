//! Batas render dokumen bersama untuk bot dan preview admin: RAM server 512 MB, jadi paling
//! banyak [`RENDER_SLOTS`] render PDF/DOCX berjalan sekaligus. Bot menunggu giliran
//! ([`acquire`]); preview langsung ditolak kalau semua slot terpakai ([`try_acquire`]).

use tokio::sync::{Semaphore, SemaphorePermit};

/// Render yang boleh berjalan sekaligus.
pub const RENDER_SLOTS: usize = 2;

static SLOTS: Semaphore = Semaphore::const_new(RENDER_SLOTS);

/// Satu slot render; lepas saat di-drop. Pindahkan ke thread atau proses render supaya slot
/// baru lepas saat render benar-benar selesai.
pub type RenderSlot = SemaphorePermit<'static>;

/// Tunggu sampai ada slot render kosong.
pub async fn acquire() -> RenderSlot {
    SLOTS
        .acquire()
        .await
        .expect("semaphore render tidak pernah ditutup")
}

/// Ambil slot render kalau ada yang kosong, tanpa menunggu.
pub fn try_acquire() -> Option<RenderSlot> {
    SLOTS.try_acquire().ok()
}

/// Slot render yang sedang kosong.
pub fn available() -> usize {
    SLOTS.available_permits()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn slots_are_shared_and_released_on_drop() {
        let first = try_acquire().expect("free slot");
        let second = acquire().await;
        assert!(
            try_acquire().is_none(),
            "only {RENDER_SLOTS} renders at once"
        );
        drop(first);
        let third = try_acquire().expect("slot freed by drop");
        drop((second, third));
        assert_eq!(available(), RENDER_SLOTS);
    }
}
