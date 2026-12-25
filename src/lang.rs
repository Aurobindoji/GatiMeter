//! English and Hindi texts.
//!
//! Every text is written where it is used, in both languages:
//! `tr!("Exit", "बंद करें")`, or `trf!("{n} disks", "{n} disk")` to format.

use std::sync::atomic::{AtomicBool, Ordering};

use windows_sys::Win32::Globalization::GetUserDefaultUILanguage;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Language {
    /// Hindi when Windows itself is in Hindi, English otherwise.
    #[default]
    Auto,
    English,
    Hindi,
}

impl Language {
    pub fn key(self) -> &'static str {
        match self {
            Language::Auto => "auto",
            Language::English => "en",
            Language::Hindi => "hi",
        }
    }

    pub fn from_key(k: &str) -> Language {
        match k {
            "en" => Language::English,
            "hi" => Language::Hindi,
            _ => Language::Auto,
        }
    }
}

static HINDI: AtomicBool = AtomicBool::new(false);

const PRIMARY_HINDI: u16 = 0x39;

pub fn set(l: Language) {
    let hindi = match l {
        Language::Hindi => true,
        Language::English => false,
        Language::Auto => unsafe { GetUserDefaultUILanguage() & 0x3FF == PRIMARY_HINDI },
    };
    HINDI.store(hindi, Ordering::Relaxed);
}

pub fn hindi() -> bool {
    HINDI.load(Ordering::Relaxed)
}

/// The text for the current language.
macro_rules! tr {
    ($en:expr, $hi:expr $(,)?) => {
        if $crate::lang::hindi() { $hi } else { $en }
    };
}

/// `format!` with the pattern for the current language.
macro_rules! trf {
    ($en:literal, $hi:literal $(, $($arg:tt)*)?) => {
        if $crate::lang::hindi() { format!($hi $(, $($arg)*)?) } else { format!($en $(, $($arg)*)?) }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_round_trip() {
        for l in [Language::Auto, Language::English, Language::Hindi] {
            assert_eq!(Language::from_key(l.key()), l);
        }
        assert_eq!(Language::from_key("fr"), Language::Auto);
    }
}
