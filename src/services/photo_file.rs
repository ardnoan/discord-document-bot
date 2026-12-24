//! Which files count as photos, the same for every chat platform.

use std::sync::LazyLock;
use std::time::Duration;

use image::ImageFormat;

use crate::domain::lang::{Text, tr};

/// Larger files are refused: the server has 512 MB in all, and Telegram bots can't fetch them.
pub const MAX_FILE_BYTES: u64 = 20 * 1024 * 1024;

/// Image files the document pipeline can read. iPhones send HEIC, which it can't.
const READABLE_IMAGES: [&str; 6] = [
    "image/jpeg",
    "image/png",
    "image/webp",
    "image/gif",
    "image/bmp",
    "image/tiff",
];
const READABLE_EXTENSIONS: [&str; 8] = ["jpg", "jpeg", "png", "webp", "gif", "bmp", "tif", "tiff"];

const NOT_AN_IMAGE: Text = Text {
    en: "not a JPG, PNG, WEBP, GIF, BMP, or TIFF image",
    id: "bukan gambar JPG, PNG, WEBP, GIF, BMP, atau TIFF",
};
const TOO_LARGE: Text = Text {
    en: "larger than 20 MB",
    id: "lebih besar dari 20 MB",
};

/// Enough of a file to recognize every readable format.
const HEAD_BYTES: usize = 32;
/// Discord wants an answer to `/upload` within 3 seconds.
const HEAD_PATIENCE: Duration = Duration::from_secs(1);
const MAX_NAMES: usize = 3;
const MAX_NAME_CHARS: usize = 40;

/// A file that is not going into the draft.
#[derive(Debug, Clone)]
pub struct Skipped {
    name: Option<String>,
    reason: Text,
}

impl Skipped {
    pub fn not_an_image(name: Option<&str>) -> Self {
        Self {
            name: name.map(str::to_string),
            reason: NOT_AN_IMAGE,
        }
    }
}

/// Judges a file by what the platform says about it.
pub fn check_label(
    mime: Option<&str>,
    name: Option<&str>,
    size: Option<u64>,
) -> Result<(), Skipped> {
    let readable = match mime {
        // Some apps don't say what they send; then the name has to do.
        None | Some("" | "application/octet-stream") => {
            let extension = name.and_then(|name| name.rsplit_once('.')).map_or("", |(_, e)| e);
            READABLE_EXTENSIONS.contains(&extension.to_ascii_lowercase().as_str())
        }
        Some(mime) => READABLE_IMAGES.contains(&mime),
    };
    if !readable {
        return Err(Skipped::not_an_image(name));
    }
    if size.unwrap_or(0) > MAX_FILE_BYTES {
        return Err(Skipped {
            name: name.map(str::to_string),
            reason: TOO_LARGE,
        });
    }
    Ok(())
}

/// Whether a file that starts with `head` really is a readable image, whatever its name says.
fn is_image(head: &[u8]) -> bool {
    matches!(
        image::guess_format(head),
        Ok(ImageFormat::Jpeg
            | ImageFormat::Png
            | ImageFormat::WebP
            | ImageFormat::Gif
            | ImageFormat::Bmp
            | ImageFormat::Tiff)
    )
}

/// Asks only for the start of a file.
pub fn head_only(request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    request.header(reqwest::header::RANGE, format!("bytes=0-{}", HEAD_BYTES - 1))
}

/// Whether the answer to a [`head_only`] request is an image. `None` when it can't be told.
pub async fn answer_is_image(answer: reqwest::Response) -> Option<bool> {
    // An empty file has no range to send.
    if answer.status() == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
        return Some(false);
    }
    let mut answer = answer.error_for_status().ok()?;
    let mut head = Vec::new();
    // Stops early when the server sends the whole file anyway.
    while head.len() < HEAD_BYTES {
        match answer.chunk().await.ok()? {
            Some(chunk) => head.extend_from_slice(&chunk),
            None => break,
        }
    }
    Some(is_image(&head))
}

/// Whether the file at `url` is an image. A file that can't be looked at in time counts as one:
/// Create Doc still names the photo that turns out to be broken.
pub async fn url_is_image(url: &str) -> bool {
    static HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| {
        reqwest::Client::builder()
            .pool_max_idle_per_host(0)
            .build()
            .unwrap_or_default()
    });
    let look = async {
        let answer = head_only(HTTP.get(url)).send().await.ok()?;
        answer_is_image(answer).await
    };
    let seen = tokio::time::timeout(HEAD_PATIENCE, look).await;
    seen.ok().flatten().unwrap_or(true)
}

/// Tells the user which files were left out and why. Empty when none were.
pub fn skipped_notice(skipped: &[Skipped]) -> String {
    let mut lines = Vec::new();
    for reason in [NOT_AN_IMAGE, TOO_LARGE] {
        let files: Vec<&Skipped> = skipped.iter().filter(|s| reason.is(&s.reason)).collect();
        if files.is_empty() {
            continue;
        }
        let mut names: Vec<String> = files
            .iter()
            .filter_map(|file| file.name.as_deref())
            .take(MAX_NAMES)
            .map(shown_name)
            .collect();
        if !names.is_empty() && files.len() > names.len() {
            names.push("…".into());
        }
        let names = if names.is_empty() {
            String::new()
        } else {
            format!(" ({})", names.join(", "))
        };
        lines.push(tr!("{} file(s) skipped{names}: {reason}.", "{} file dilewati{names}: {reason}.", files.len()));
    }
    lines.join("\n")
}

/// A file name as code, so nothing in it formats the message or mentions anyone.
fn shown_name(name: &str) -> String {
    let clean: String = name
        .chars()
        .filter(|c| *c != '`' && !c.is_control())
        .collect();
    if clean.chars().count() <= MAX_NAME_CHARS {
        return format!("`{clean}`");
    }
    let start: String = clean.chars().take(MAX_NAME_CHARS - 1).collect();
    format!("`{start}…`")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::image_proc::make_placeholder_jpeg;

    #[test]
    fn labels_decide_first() {
        let ok = |mime, name| check_label(mime, Some(name), Some(1000)).is_ok();
        assert!(ok(Some("image/png"), "a.png"));
        assert!(ok(None, "FOTO.JPG"));
        assert!(ok(Some("application/octet-stream"), "a.tiff"));
        assert!(!ok(Some("text/plain; charset=utf-8"), "catatan.txt"));
        assert!(!ok(Some("image/heic"), "IMG_1.HEIC"));
        assert!(!ok(Some("image/svg+xml"), "logo.svg"));
        // The type counts, not a name that says otherwise.
        assert!(!ok(Some("text/plain"), "catatan.jpg"));
        assert!(!ok(None, "tanpa-akhiran"));
        assert!(check_label(Some("image/png"), None, Some(MAX_FILE_BYTES + 1)).is_err());
    }

    #[test]
    fn content_decides_in_the_end() {
        assert!(is_image(&make_placeholder_jpeg(20, 20).unwrap()[..HEAD_BYTES]));
        assert!(is_image(b"\x89PNG\r\n\x1a\n"));
        assert!(is_image(b"RIFF\x00\x00\x00\x00WEBPVP8 "));
        assert!(!is_image(b"ini hanya catatan yang diganti nama jadi .jpg"));
        assert!(!is_image(b"\x00\x00\x00\x18ftypheic\x00\x00\x00\x00"));
        assert!(!is_image(b""));
    }

    #[test]
    fn the_notice_names_files_safely() {
        assert_eq!(skipped_notice(&[]), "");
        let file = |name: &str| Skipped::not_an_image(Some(name));
        let one = skipped_notice(&[file("a`**@everyone**`.txt")]);
        assert!(one.contains("(`a**@everyone**.txt`)"), "{one}");
        let many = skipped_notice(&[file("1.txt"), file("2.txt"), file("3.txt"), file("4.txt")]);
        assert!(many.contains("`3.txt`, …") && !many.contains("4.txt"), "{many}");
        let long = skipped_notice(&[file(&"x".repeat(500))]);
        assert!(long.chars().count() < 160, "{long}");
        assert!(!skipped_notice(&[Skipped::not_an_image(None)]).contains('('));
    }
}
