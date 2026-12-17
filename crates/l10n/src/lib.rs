//! Localised text: string tables, fallback chains, plurals and argument
//! formatting.
//!
//! - [`Locale`] — `language[-Script][-REGION]` identifiers and the chain
//!   a lookup falls back along (`tr-TR`, then `tr`, then `en`).
//! - [`Message`] — a pattern with named or positional arguments, plural
//!   forms chosen by the language's CLDR rule, ordinal forms and
//!   selections (the ICU `MessageFormat` subset).
//! - [`plural_category`] / [`ordinal_category`] — the rules themselves.
//! - [`format_integer`], [`format_decimal`], [`format_percent`] —
//!   numbers with the language's separators; [`format_compact`] — in
//!   its short scale (`1.2K`).
//! - [`to_upper`], [`to_lower`], [`capitalize`] — case mapping that
//!   keeps Turkish dotted and dotless i apart.
//! - [`format_list`] — "A, B and C" with the language's own separators
//!   and conjunction.
//! - [`Localizer`] — tables for many locales loaded from CSV or JSON,
//!   the active locale, missing-key reporting, pseudo-localisation, and
//!   a revision counter that tells interfaces when to refresh.
//!
//! # Contract
//!
//! - **Nothing here panics and nothing here reads a file**: tables come
//!   in as bytes and every malformed input is a named [`L10nError`].
//! - **A lookup always produces text.** A key no table has yields the
//!   key itself and is recorded; a placeholder with no argument is
//!   written back as `{name}`. A missing translation is a visible gap,
//!   never a crash and never an empty label.
//! - **Rules follow the active locale.** Plural categories, separators
//!   and case mapping are those of the locale in use, including when the
//!   text had to come from the fallback language.
//! - **No ambient state.** The locale in use is the one set on the
//!   [`Localizer`]; nothing reads the operating system's settings.
//!
//! # Example
//!
//! ```
//! use renew_l10n::{Locale, Localizer};
//!
//! let table = "key,en,tr\n\
//!              play,Play,Oyna\n\
//!              apples,\"{n, plural, one {# apple} other {# apples}}\",\"{n, plural, other {# elma}}\"\n";
//! let mut text = Localizer::new(Locale::EN);
//! text.load_csv(table.as_bytes())?;
//! assert_eq!(text.format("apples", &[("n", 1.into())]), "1 apple");
//!
//! let seen = text.revision();
//! text.set_locale(Locale::parse("tr-TR")?);
//! assert_ne!(text.revision(), seen); // time to re-lay-out
//! assert_eq!(text.text("play"), "Oyna");
//! assert_eq!(text.format("apples", &[("n", 2500.into())]), "2.500 elma");
//! # Ok::<(), renew_l10n::L10nError>(())
//! ```

#![deny(clippy::print_stdout, clippy::print_stderr)]

mod case;
mod catalog;
mod error;
mod list;
mod locale;
mod message;
mod number;
mod plural;
mod pseudo;

pub use case::{capitalize, lower, to_lower, to_upper, upper};
pub use catalog::{InvalidEntry, LoadSummary, Localizer};
pub use error::L10nError;
pub use list::{ListStyle, format_list};
pub use locale::Locale;
pub use message::{Arg, Message};
pub use number::{
    format_compact, format_compact_number, format_decimal, format_integer, format_number,
    format_percent,
};
pub use plural::{Number, PluralCategory, ordinal_category, plural_category};
pub use pseudo::{Pseudo, accented, pseudo_localize, push_accented};
