//! Batas render dokumen bersama untuk bot dan preview admin: RAM server 512 MB, jadi paling
//! banyak [`RENDER_SLOTS`] render PDF/DOCX berjalan sekaligus. Bot menunggu giliran dengan batas
//! waktu ([`run_render`]); preview langsung ditolak kalau semua slot terpakai ([`try_acquire`]).

use std::time::Duration;

use tokio::sync::{Semaphore, SemaphorePermit};

use crate::domain::lang::{self, Text, tr};

/// Render yang boleh berjalan sekaligus.
pub const RENDER_SLOTS: usize = 2;

/// Paling lama bot menunggu slot render kosong.
pub const SLOT_TIMEOUT: Duration = Duration::from_secs(60);
/// Paling lama bot menunggu satu render selesai.
pub const RENDER_TIMEOUT: Duration = Duration::from_secs(120);

pub const SLOT_TIMEOUT_MESSAGE: Text = Text {
    en: "The server is busy making other documents. Try again in a moment.",
    id: "Server sedang sibuk membuat dokumen lain. Coba lagi sebentar.",
};
pub const RENDER_TIMEOUT_MESSAGE: Text = Text {
    en: "The document took too long to build. Ask an admin to check this template with Preview.",
    id: "Dokumen terlalu lama disusun. Minta admin memeriksa template ini lewat Preview.",
};

/// Batas waktu yang dipakai [`run_render`].
#[derive(Debug, Clone, Copy)]
pub struct RenderTimeouts {
    pub slot: Duration,
    pub render: Duration,
}

impl Default for RenderTimeouts {
    fn default() -> Self {
        Self {
            slot: SLOT_TIMEOUT,
            render: RENDER_TIMEOUT,
        }
    }
}

tokio::task_local! {
    /// Pengganti batas waktu, hanya untuk satu task supaya test lain tidak terpengaruh.
    static TIMEOUTS_FOR_TESTS: RenderTimeouts;
}

/// Jalankan `future` dengan batas waktu lain. Untuk test.
#[doc(hidden)]
pub async fn with_timeouts_for_tests<F: Future>(timeouts: RenderTimeouts, future: F) -> F::Output {
    TIMEOUTS_FOR_TESTS.scope(timeouts, future).await
}

#[cfg(test)]
tokio::task_local! {
    /// Jeda di dalam thread render, supaya test batas waktu tidak bergantung pada kecepatan mesin.
    pub(crate) static RENDER_DELAY: Duration;
}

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

/// Render satu dokumen bot di thread terpisah, setelah mendapat slot. Menunggu slot dan menunggu
/// render sama-sama dibatasi ([`RenderTimeouts`]), supaya render yang macet tidak membuat dokumen
/// berikutnya menunggu diam-diam selamanya.
///
/// Thread render tidak bisa dihentikan dari luar. Kalau waktunya habis, pemanggil mendapat error,
/// tetapi thread itu tetap jalan dan tetap memegang slotnya sampai selesai sendiri: RAM dan CPU-nya
/// memang masih terpakai. Kalau semua slot dipegang render macet, dokumen berikutnya gagal dengan
/// [`SLOT_TIMEOUT_MESSAGE`] sampai render itu selesai atau server di-restart.
pub async fn run_render<T: Send + 'static>(
    doc_slug: &str,
    template_id: i64,
    render: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> anyhow::Result<T> {
    let timeouts = TIMEOUTS_FOR_TESTS.try_with(|t| *t).unwrap_or_default();
    let Ok(slot) = tokio::time::timeout(timeouts.slot, acquire()).await else {
        tracing::error!(
            doc = %doc_slug,
            template_id,
            waited = ?timeouts.slot,
            "Semua slot render masih terpakai; dokumen dibatalkan"
        );
        anyhow::bail!(SLOT_TIMEOUT_MESSAGE);
    };
    #[cfg(test)]
    let delay = RENDER_DELAY.try_with(|d| *d).unwrap_or_default();
    let lang = lang::current();
    let thread = tokio::task::spawn_blocking(move || {
        let _slot = slot;
        #[cfg(test)]
        std::thread::sleep(delay);
        lang::sync_scope(lang, render)
    });
    match tokio::time::timeout(timeouts.render, thread).await {
        Ok(Ok(rendered)) => rendered,
        Ok(Err(e)) => anyhow::bail!(tr!("Rendering the document panicked: {e}", "Render dokumen panik: {e}")),
        Err(_) => {
            tracing::error!(
                doc = %doc_slug,
                template_id,
                waited = ?timeouts.render,
                "Render dokumen terlalu lama; thread-nya tetap memegang slot render sampai selesai"
            );
            anyhow::bail!(RENDER_TIMEOUT_MESSAGE)
        }
    }
}

/// Slot render yang sedang kosong.
pub fn available() -> usize {
    SLOTS.available_permits()
}

/// Test di crate ini yang memakai atau menghitung slot berjalan bergantian.
#[cfg(test)]
pub(crate) static SLOT_TESTS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Tunggu sampai semua slot kosong lagi (thread render dari test sudah selesai).
#[cfg(test)]
pub(crate) async fn wait_until_idle() {
    for _ in 0..3000 {
        if available() == RENDER_SLOTS {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("render slots were never given back");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[tokio::test]
    async fn slots_are_shared_and_released_on_drop() {
        let _serial = SLOT_TESTS.lock().await;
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

    #[tokio::test]
    async fn hung_renders_time_out_and_keep_their_slots() {
        let _serial = SLOT_TESTS.lock().await;
        let short = RenderTimeouts {
            slot: Duration::from_millis(100),
            render: Duration::from_millis(100),
        };
        let mut release = Vec::new();
        for held in 1..=RENDER_SLOTS {
            // A render that ends only when the test says so.
            let (tx, rx) = mpsc::channel::<()>();
            release.push(tx);
            let hung = run_render("d2p", 7, move || {
                let _ = rx.recv();
                Ok(())
            });
            let error = with_timeouts_for_tests(short, hung).await.unwrap_err();
            assert_eq!(error.to_string(), RENDER_TIMEOUT_MESSAGE);
            assert_eq!(available(), RENDER_SLOTS - held, "the thread still runs");
        }
        // Every slot hangs: the next document fails instead of waiting forever.
        let next = with_timeouts_for_tests(short, run_render("d2p", 7, || Ok(1))).await;
        assert_eq!(next.unwrap_err().to_string(), SLOT_TIMEOUT_MESSAGE);

        // The renders end at last and give their slots back.
        drop(release);
        wait_until_idle().await;
        assert_eq!(run_render("d2p", 7, || Ok(2)).await.unwrap(), 2);
    }

    #[tokio::test]
    async fn render_errors_and_panics_are_reported() {
        let _serial = SLOT_TESTS.lock().await;
        let failed = run_render::<()>("d2p", 7, || anyhow::bail!("template rusak")).await;
        assert_eq!(failed.unwrap_err().to_string(), "template rusak");
        let panicked = run_render::<()>("d2p", 7, || panic!("boom")).await;
        assert!(panicked.unwrap_err().to_string().contains("panik"));
        assert_eq!(available(), RENDER_SLOTS);
    }
}
