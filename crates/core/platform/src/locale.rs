//! The user's preferred interface languages, as the system reports them.
//!
//! One question, asked of the operating system rather than guessed: a
//! localisation layer picks the first language it has a table for.
//! Tags are returned as text rather than a typed locale, so this crate
//! needs no localisation crate; they are BCP 47 in form (`tr-TR`), with
//! underscores turned into hyphens where a system wrote them.
//!
//! - **Windows**: the user's preferred UI languages, most preferred
//!   first, and the user's default locale if that list is empty.
//! - **Everything else** (Linux, other Unix, and macOS for a process
//!   launched from a shell): the environment, as the C library reads it —
//!   `LANGUAGE` (a colon-separated list), then the effective messages
//!   locale, the first set of `LC_ALL`, `LC_MESSAGES` and `LANG`. The
//!   encoding and modifier are stripped (`tr_TR.UTF-8@euro` is `tr-TR`)
//!   and `C` / `POSIX` are ignored. A macOS application launched from the
//!   Finder usually has none of these set and gets an empty list.

/// The most tags returned; a longer list from the system is cut here.
const MAX_LOCALES: usize = 32;

/// The user's preferred interface languages as BCP 47 tags, most
/// preferred first (`["tr-TR", "en-US"]`), without repeats. Empty when the
/// system does not say. Never fails and never blocks.
#[must_use]
pub fn preferred_locales() -> Vec<String> {
    let mut found = Vec::new();
    for tag in sys::system_locales() {
        push_tag(&mut found, &tag);
    }
    found
}

/// Add `raw` to `out` as a tag, if it is one and is not there yet.
fn push_tag(out: &mut Vec<String>, raw: &str) {
    if out.len() >= MAX_LOCALES {
        return;
    }
    // `tr_TR.UTF-8@euro`: drop the modifier, then the encoding.
    let tag = raw.split('@').next().unwrap_or("");
    let tag = tag.split('.').next().unwrap_or("").trim();
    if tag.is_empty() || tag == "C" || tag == "POSIX" {
        return;
    }
    let well_formed = tag
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-');
    if !well_formed {
        return;
    }
    let tag = tag.replace('_', "-");
    if !out.contains(&tag) {
        out.push(tag);
    }
}

/// The environment's answer, read through `get` so it can be tested
/// without touching the process environment.
#[cfg_attr(windows, allow(dead_code))]
fn from_environment(get: &dyn Fn(&str) -> Option<String>) -> Vec<String> {
    let mut raw = Vec::new();
    if let Some(list) = get("LANGUAGE") {
        raw.extend(list.split(':').map(str::to_string));
    }
    let effective = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .filter_map(get)
        .find(|value| !value.is_empty());
    raw.extend(effective);
    raw
}

#[cfg(not(windows))]
mod sys {
    pub(super) fn system_locales() -> Vec<String> {
        super::from_environment(&|name| std::env::var(name).ok())
    }
}

#[cfg(windows)]
mod sys {
    #![allow(unsafe_code)]

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetUserPreferredUILanguages(
            flags: u32,
            count: *mut u32,
            buffer: *mut u16,
            length: *mut u32,
        ) -> i32;
        fn GetUserDefaultLocaleName(name: *mut u16, length: i32) -> i32;
    }

    /// Ask for language names ("en-US") rather than numeric identifiers.
    const MUI_LANGUAGE_NAME: u32 = 0x8;
    /// The longest locale name the system writes, with its NUL.
    const LOCALE_NAME_MAX_LENGTH: usize = 85;
    /// The same, as the call takes it.
    const LOCALE_NAME_MAX_LENGTH_I32: i32 = 85;
    /// The most UTF-16 units of language list read; a longer answer is
    /// treated as no answer.
    const MAX_LIST_UNITS: u32 = 4096;

    pub(super) fn system_locales() -> Vec<String> {
        let mut tags = preferred_ui_languages();
        if tags.is_empty() {
            tags.extend(default_locale());
        }
        tags
    }

    /// The preferred UI languages: a list of NUL-separated names ending
    /// in an empty one.
    fn preferred_ui_languages() -> Vec<String> {
        let mut count = 0u32;
        let mut length = 0u32;
        // SAFETY: a size query: a null buffer with a zero length asks the
        // system to write only the two counts, into locals.
        let sized = unsafe {
            GetUserPreferredUILanguages(
                MUI_LANGUAGE_NAME,
                &raw mut count,
                core::ptr::null_mut(),
                &raw mut length,
            )
        };
        if sized == 0 || length == 0 || length > MAX_LIST_UNITS {
            return Vec::new();
        }
        let mut buffer = vec![0u16; length as usize];
        // SAFETY: `buffer` holds exactly `length` units, the size the
        // system asked for, and the counts are locals.
        let read = unsafe {
            GetUserPreferredUILanguages(
                MUI_LANGUAGE_NAME,
                &raw mut count,
                buffer.as_mut_ptr(),
                &raw mut length,
            )
        };
        if read == 0 {
            return Vec::new();
        }
        let used = buffer.get(..length as usize).unwrap_or(&buffer);
        used.split(|unit| *unit == 0)
            .filter(|name| !name.is_empty())
            .map(String::from_utf16_lossy)
            .collect()
    }

    fn default_locale() -> Option<String> {
        let mut buffer = [0u16; LOCALE_NAME_MAX_LENGTH];
        // SAFETY: the buffer is a local of the stated length, which is the
        // documented maximum the call writes.
        let written =
            unsafe { GetUserDefaultLocaleName(buffer.as_mut_ptr(), LOCALE_NAME_MAX_LENGTH_I32) };
        // `written` counts the NUL; nought is failure.
        let units = usize::try_from(written).ok()?.checked_sub(1)?;
        buffer
            .get(..units)
            .filter(|name| !name.is_empty())
            .map(String::from_utf16_lossy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(pairs: &[(&str, &str)]) -> Vec<String> {
        let mut out = Vec::new();
        let get = |name: &str| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_string())
        };
        for raw in from_environment(&get) {
            push_tag(&mut out, &raw);
        }
        out
    }

    #[test]
    fn the_environment_is_read_in_the_c_library_s_order() {
        assert_eq!(
            read(&[
                ("LANGUAGE", "tr_TR:de::C"),
                ("LC_ALL", ""),
                ("LC_MESSAGES", "en_GB.UTF-8@euro"),
                ("LANG", "fr_FR.UTF-8"),
            ]),
            ["tr-TR", "de", "en-GB"]
        );
        assert_eq!(read(&[("LANG", "C.UTF-8")]), Vec::<String>::new());
        assert_eq!(read(&[("LANG", "POSIX")]), Vec::<String>::new());
        assert_eq!(read(&[]), Vec::<String>::new());
        // Repeats and garbage are dropped.
        assert_eq!(
            read(&[("LANGUAGE", "en_US:en_US:../../x:pt_BR"), ("LANG", "en_US")]),
            ["en-US", "pt-BR"]
        );
        let many = "en:".repeat(1000)
            + &(0..100)
                .map(|n| format!("x{n}"))
                .collect::<Vec<_>>()
                .join(":");
        assert_eq!(read(&[("LANGUAGE", &many)]).len(), MAX_LOCALES);
    }

    /// A tag with characters no language tag has is dropped whole, not
    /// repaired into something that looks valid.
    #[test]
    fn a_tag_with_foreign_characters_is_refused() {
        assert_eq!(read(&[("LANGUAGE", "en US:de!:pt_BR:türk")]), ["pt-BR"]);
    }

    #[test]
    fn the_system_answers_without_failing() {
        // Whatever this machine is set to; on a configured desktop it is
        // at least one tag, each well formed.
        let tags = preferred_locales();
        assert!(!tags.contains(&String::new()), "{tags:?}");
        assert!(!tags.concat().contains('_'), "{tags:?}");
        // Every Windows installation has a display language.
        #[cfg(windows)]
        assert!(
            tags.first()
                .is_some_and(|tag| tag.len() >= 2 && tag.is_ascii()),
            "{tags:?}"
        );
    }
}
