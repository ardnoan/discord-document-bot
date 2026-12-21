//! Waktu dokumen dalam WIB (UTC+7, tanpa daylight saving).
//!
//! Modul inti netral platform: jangan import modul Discord di sini.

use chrono::{DateTime, FixedOffset, Utc};

/// Offset WIB dalam detik (UTC+7).
const WIB_OFFSET_SECS: i32 = 7 * 3600;

/// Satu titik waktu dokumen, sudah diformat untuk isi dokumen dan nama file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocTimestamp {
    /// `21/12/2026` (isi dokumen)
    pub date_display: String,
    /// `14:19` (isi dokumen)
    pub time_display: String,
    /// `21-12-2026` (nama file)
    pub date_file: String,
    /// `14-19` (nama file)
    pub time_file: String,
}

impl DocTimestamp {
    /// `21/12/2026 14:19 WIB`
    pub fn display(&self) -> String {
        format!("{} {} WIB", self.date_display, self.time_display)
    }
}

pub fn wib_offset() -> FixedOffset {
    FixedOffset::east_opt(WIB_OFFSET_SECS).expect("offset WIB valid")
}

/// Ubah waktu UTC menjadi waktu WIB yang sudah diformat.
pub fn wib_timestamp(utc: DateTime<Utc>) -> DocTimestamp {
    let wib = utc.with_timezone(&wib_offset());
    DocTimestamp {
        date_display: wib.format("%d/%m/%Y").to_string(),
        time_display: wib.format("%H:%M").to_string(),
        date_file: wib.format("%d-%m-%Y").to_string(),
        time_file: wib.format("%H-%M").to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn wib_timestamp_formats_and_crosses_midnight() {
        let ts = wib_timestamp(Utc.with_ymd_and_hms(2026, 12, 21, 7, 19, 0).unwrap());
        assert_eq!(
            (
                ts.date_display.as_str(),
                ts.time_display.as_str(),
                ts.date_file.as_str(),
                ts.time_file.as_str()
            ),
            ("21/12/2026", "14:19", "21-12-2026", "14-19")
        );
        assert_eq!(ts.display(), "21/12/2026 14:19 WIB");

        let late = wib_timestamp(Utc.with_ymd_and_hms(2026, 12, 21, 17, 30, 0).unwrap());
        assert_eq!(late.date_display, "22/12/2026");
        assert_eq!(late.time_display, "00:30");
        assert_eq!(late.date_file, "22-12-2026");
        assert_eq!(late.time_file, "00-30");
    }
}
