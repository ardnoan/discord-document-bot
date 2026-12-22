//! Tombol dan menu yang dihasilkan alur inti. Setiap adaptor platform menggambarnya sendiri.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonStyle {
    Primary,
    Secondary,
    Success,
    Danger,
}

#[derive(Debug, Clone)]
pub struct ButtonDef {
    pub label: String,
    /// Dikirim kembali oleh platform saat tombol ditekan.
    pub custom_id: String,
    pub style: ButtonStyle,
}

impl ButtonDef {
    fn new(label: impl Into<String>, custom_id: impl Into<String>, style: ButtonStyle) -> Self {
        Self {
            label: label.into(),
            custom_id: custom_id.into(),
            style,
        }
    }

    pub fn primary(label: impl Into<String>, custom_id: impl Into<String>) -> Self {
        Self::new(label, custom_id, ButtonStyle::Primary)
    }

    pub fn secondary(label: impl Into<String>, custom_id: impl Into<String>) -> Self {
        Self::new(label, custom_id, ButtonStyle::Secondary)
    }

    pub fn success(label: impl Into<String>, custom_id: impl Into<String>) -> Self {
        Self::new(label, custom_id, ButtonStyle::Success)
    }

    pub fn danger(label: impl Into<String>, custom_id: impl Into<String>) -> Self {
        Self::new(label, custom_id, ButtonStyle::Danger)
    }
}

pub type ButtonRows = Vec<Vec<ButtonDef>>;

/// Satu menu pilihan: `options` berisi pasangan `(label, nilai)`.
#[derive(Debug, Clone)]
pub struct SelectDef {
    pub custom_id: String,
    pub placeholder: String,
    pub options: Vec<(String, String)>,
}
