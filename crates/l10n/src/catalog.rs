//! The string catalogue: tables per locale, the active locale, and the
//! chain a lookup falls back along.

use crate::error::L10nError;
use crate::locale::Locale;
use crate::message::{Arg, Message};
use crate::pseudo::{self, Pseudo};
use renew_csv::{Options, Reader, Trim};
use renew_json::{Json, Kind, Value, relaxed};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Mutex, PoisonError};

/// Separator between the levels of a nested JSON table (`menu.play`).
const KEY_SEPARATOR: char = '.';
/// The most keys remembered by the missing-key and fallback reports.
const MAX_REPORTED: usize = 4096;

/// One entry of a table that could not be used as written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvalidEntry {
    /// The entry's key.
    pub key: String,
    /// The locale whose text is at fault.
    pub locale: Locale,
    /// What is wrong with it.
    pub error: L10nError,
}

/// What loading a table did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LoadSummary {
    /// Texts added.
    pub added: usize,
    /// Texts that replaced one already loaded for the same key and
    /// locale.
    pub replaced: usize,
    /// Entries whose pattern is malformed. Each is still loaded, as
    /// literal text, so the game shows something; fix the table.
    pub invalid: Vec<InvalidEntry>,
    /// Problems with the table's layout that loading worked around, one
    /// sentence each: an empty column header (the column is skipped), two
    /// columns naming one locale (the first is used), a ragged row.
    pub notes: Vec<String>,
}

/// Texts parsed from one table, waiting to be merged: a table that fails
/// part-way changes nothing.
#[derive(Default)]
struct Staged {
    entries: Vec<(Locale, String, Message)>,
    summary: LoadSummary,
}

impl Staged {
    /// Stage `pattern`, or its literal text if it does not parse.
    fn store(&mut self, locale: Locale, key: &str, pattern: &str) {
        let message = Message::parse(pattern).unwrap_or_else(|error| {
            self.summary.invalid.push(InvalidEntry {
                key: key.to_owned(),
                locale,
                error,
            });
            Message::literal(pattern)
        });
        self.entries.push((locale, key.to_owned(), message));
    }
}

/// String tables for any number of locales, and the locale in use.
///
/// Lookups take `&self`, so one catalogue can be shared by everything
/// that draws text. Keys that were asked for and not found are
/// remembered for [`missing`](Self::missing).
#[derive(Debug)]
pub struct Localizer {
    tables: BTreeMap<Locale, HashMap<String, Message>>,
    fallback: Locale,
    locale: Locale,
    /// The active locale and its parents, then the fallback and its.
    chain: Vec<Locale>,
    /// How many leading entries of `chain` are the active locale's own.
    own: usize,
    revision: u64,
    pseudo: Option<Pseudo>,
    missing: Mutex<BTreeSet<String>>,
    fallbacks: Mutex<BTreeSet<String>>,
}

/// Remember `key` in a report set, within its bound.
fn remember(set: &Mutex<BTreeSet<String>>, key: &str) {
    let mut set = set.lock().unwrap_or_else(PoisonError::into_inner);
    if set.len() < MAX_REPORTED && !set.contains(key) {
        set.insert(key.to_owned());
    }
}

fn drain(set: &Mutex<BTreeSet<String>>) -> Vec<String> {
    set.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .cloned()
        .collect()
}

impl Localizer {
    /// An empty catalogue whose language of last resort is `fallback` —
    /// the language every key is written in first. The active locale
    /// starts as `fallback`.
    #[must_use]
    pub fn new(fallback: Locale) -> Self {
        let mut localizer = Self {
            tables: BTreeMap::new(),
            fallback,
            locale: fallback,
            chain: Vec::new(),
            own: 0,
            revision: 0,
            pseudo: None,
            missing: Mutex::new(BTreeSet::new()),
            fallbacks: Mutex::new(BTreeSet::new()),
        };
        localizer.rebuild_chain();
        localizer
    }

    fn rebuild_chain(&mut self) {
        self.chain = self.locale.chain(&self.fallback);
        self.own = 1 + core::iter::successors(self.locale.parent(), Locale::parent).count();
    }

    fn changed(&mut self) {
        self.revision += 1;
    }

    /// A counter that goes up whenever what a lookup would return may
    /// have changed: the locale was switched, a table was loaded, or
    /// pseudo-localisation was turned on or off. Interface code compares
    /// it with the value it last saw to know when to re-lay-out its
    /// text.
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// The active locale.
    #[must_use]
    pub const fn locale(&self) -> Locale {
        self.locale
    }

    /// The language of last resort.
    #[must_use]
    pub const fn fallback(&self) -> Locale {
        self.fallback
    }

    /// Switch the active locale. Any locale is accepted: with no table
    /// of its own (or of a parent) every lookup simply falls back.
    pub fn set_locale(&mut self, locale: Locale) {
        if locale != self.locale {
            self.locale = locale;
            self.rebuild_chain();
            self.clear_reports();
            self.changed();
        }
    }

    /// The order tables are searched in: `tr-TR`, `tr`, `en`.
    #[must_use]
    pub fn chain(&self) -> &[Locale] {
        &self.chain
    }

    /// Every locale that has a table, sorted.
    #[must_use]
    pub fn locales(&self) -> Vec<Locale> {
        self.tables.keys().copied().collect()
    }

    /// From `wanted` — a player's preferred languages, best first — the
    /// first that a table can serve, exactly or through a parent
    /// (`pt-PT` is served by a `pt` table). `None` if none can.
    #[must_use]
    pub fn best_match(&self, wanted: &[Locale]) -> Option<Locale> {
        wanted.iter().copied().find(|locale| {
            core::iter::successors(Some(*locale), Locale::parent)
                .any(|candidate| self.tables.contains_key(&candidate))
        })
    }

    /// Turn pseudo-localisation on (`Some`) or off (`None`).
    pub fn set_pseudo(&mut self, pseudo: Option<Pseudo>) {
        if pseudo != self.pseudo {
            self.pseudo = pseudo;
            self.changed();
        }
    }

    /// Add or replace one text. Answers whether one was replaced.
    ///
    /// # Errors
    ///
    /// [`L10nError::InvalidMessage`] if `pattern` is malformed; nothing
    /// is stored.
    pub fn insert(&mut self, locale: Locale, key: &str, pattern: &str) -> Result<bool, L10nError> {
        let message = Message::parse(pattern)?;
        let replaced = self
            .tables
            .entry(locale)
            .or_default()
            .insert(key.to_owned(), message)
            .is_some();
        self.changed();
        Ok(replaced)
    }

    /// Merge a table that loaded completely, and announce the change.
    fn commit(&mut self, staged: Staged) -> LoadSummary {
        let mut summary = staged.summary;
        for (locale, key, message) in staged.entries {
            let table = self.tables.entry(locale).or_default();
            if table.insert(key, message).is_some() {
                summary.replaced += 1;
            } else {
                summary.added += 1;
            }
        }
        self.changed();
        summary
    }

    /// Load a CSV string table holding any number of locales.
    ///
    /// The first row is a header: the first column holds the keys and
    /// every other column is named with a locale tag (`key,en,tr,de-AT`).
    /// A column whose header starts with `#`, or is `comment`, `context`
    /// or `notes`, is ignored, so translators' notes can live in the
    /// table. An empty cell means "not translated" and falls back; write
    /// `""` for a text that really is empty. Rows with an empty key and
    /// lines starting with `#` are skipped.
    ///
    /// The table is read the way spreadsheets write it (the CSV reader's
    /// tolerant mode): a quote inside an unquoted cell is an ordinary
    /// character and a short row lacks its last cells (listed in
    /// [`LoadSummary::notes`]). Columns with an empty header are skipped,
    /// and of two columns naming one locale (`en`, `EN`) the first is
    /// used; both are listed in the notes too. Damage is not read
    /// around: a quote that is never closed (it would swallow every row
    /// after it) and text that is not UTF-8 (a table saved in a legacy
    /// encoding) refuse the table, naming the line.
    ///
    /// A table that fails to load changes nothing: texts are merged only
    /// once the whole table has been read.
    ///
    /// # Errors
    ///
    /// [`L10nError::Csv`] for a table that cannot be read even so —
    /// [`CsvError::UnterminatedQuote`](renew_csv::CsvError::UnterminatedQuote),
    /// [`CsvError::InvalidUtf8`](renew_csv::CsvError::InvalidUtf8), or a
    /// row over the field limits — [`L10nError::InvalidLocale`] for a
    /// column header that is not a locale, and
    /// [`L10nError::InvalidTable`] for a table with no locale columns.
    /// Malformed *messages* are not errors: see [`LoadSummary::invalid`].
    pub fn load_csv(&mut self, bytes: &[u8]) -> Result<LoadSummary, L10nError> {
        let options = Options::new().trim(Trim::Headers).comment("#").tolerant();
        let mut reader = Reader::new(bytes, options)?;
        if let Some(damage) = reader.repairs().to_error() {
            return Err(damage.into());
        }
        let mut staged = Staged::default();
        let mut columns: Vec<(usize, Locale)> = Vec::new();
        for (index, header) in reader.headers().iter().enumerate().skip(1) {
            let ignored = header.starts_with('#')
                || ["comment", "context", "notes"]
                    .iter()
                    .any(|name| header.eq_ignore_ascii_case(name));
            if ignored {
                continue;
            }
            if header.is_empty() {
                staged.summary.notes.push(format!(
                    "column {} has no header and was skipped",
                    index + 1
                ));
                continue;
            }
            let locale = Locale::parse(header)?;
            if columns.iter().any(|&(_, seen)| seen == locale) {
                staged.summary.notes.push(format!(
                    "column {} ({header:?}) names locale {locale} again and was skipped",
                    index + 1
                ));
                continue;
            }
            columns.push((index, locale));
        }
        if columns.is_empty() {
            return Err(L10nError::InvalidTable {
                reason: "the header names no locale columns",
            });
        }
        let width = reader.headers().len();
        while let Some(row) = reader.next_row()? {
            let key = row.get(0).unwrap_or("").trim();
            if key.is_empty() {
                continue;
            }
            if row.len() != width && staged.summary.notes.len() < 64 {
                staged.summary.notes.push(format!(
                    "line {} has {} cells where the header has {width}",
                    row.line(),
                    row.len()
                ));
            }
            for &(index, locale) in &columns {
                let text = row.get(index).unwrap_or("");
                if text.is_empty() && !row.was_quoted(index) {
                    continue;
                }
                staged.store(locale, key, text);
            }
        }
        if let Some(damage) = reader.repairs().to_error() {
            return Err(damage.into());
        }
        Ok(self.commit(staged))
    }

    /// Load a JSON string table for one locale.
    ///
    /// The document is an object of texts; nested objects make dotted
    /// keys, so `{"menu": {"play": "Play"}}` defines `menu.play`.
    /// Comments and trailing commas are accepted.
    ///
    /// # Errors
    ///
    /// [`L10nError::Json`] for malformed JSON and
    /// [`L10nError::InvalidTable`] if the document is not an object or
    /// holds anything other than strings and objects. A table that fails
    /// changes nothing.
    pub fn load_json(&mut self, locale: Locale, bytes: &[u8]) -> Result<LoadSummary, L10nError> {
        let strict = relaxed::to_strict(bytes)?;
        let document = Json::parse(&strict).map_err(relaxed::RelaxedError::Json)?;
        let mut staged = Staged::default();
        Self::load_object(locale, document.root(), &mut staged)?;
        Ok(self.commit(staged))
    }

    /// Load a JSON string table holding several locales: an object whose
    /// members are locale tags, each holding a table as
    /// [`load_json`](Self::load_json) reads it.
    ///
    /// # Errors
    ///
    /// As [`load_json`](Self::load_json), plus
    /// [`L10nError::InvalidLocale`] for a member name that is not a
    /// locale.
    pub fn load_json_locales(&mut self, bytes: &[u8]) -> Result<LoadSummary, L10nError> {
        let strict = relaxed::to_strict(bytes)?;
        let document = Json::parse(&strict).map_err(relaxed::RelaxedError::Json)?;
        let members = document
            .root()
            .entries()
            .map_err(|_| L10nError::InvalidTable {
                reason: "the document is not an object",
            })?;
        let mut staged = Staged::default();
        for (tag, table) in members {
            let locale = Locale::parse(&tag.decode())?;
            Self::load_object(locale, table, &mut staged)?;
        }
        Ok(self.commit(staged))
    }

    fn load_object(locale: Locale, root: Value<'_>, staged: &mut Staged) -> Result<(), L10nError> {
        if root.kind() != Kind::Object {
            return Err(L10nError::InvalidTable {
                reason: "a string table must be a JSON object",
            });
        }
        // An explicit work list; the reader bounds the nesting.
        let mut pending: Vec<(String, Value<'_>)> = vec![(String::new(), root)];
        while let Some((prefix, object)) = pending.pop() {
            for (name, value) in object.entries().into_iter().flatten() {
                let mut key = prefix.clone();
                if !key.is_empty() {
                    key.push(KEY_SEPARATOR);
                }
                name.decode_into(&mut key);
                match value.kind() {
                    Kind::Object => pending.push((key, value)),
                    Kind::String => {
                        let text = value
                            .as_str()
                            .map(renew_json::Str::decode)
                            .unwrap_or_default();
                        staged.store(locale, &key, &text);
                    }
                    _ => {
                        return Err(L10nError::InvalidTable {
                            reason: "a string table holds only strings and nested objects",
                        });
                    }
                }
            }
        }
        Ok(())
    }

    /// The message for `key` and the locale of the table that served it.
    fn find(&self, key: &str) -> Option<(&Message, &Locale)> {
        for (index, locale) in self.chain.iter().enumerate() {
            if let Some(message) = self.tables.get(locale).and_then(|table| table.get(key)) {
                if index >= self.own {
                    remember(&self.fallbacks, key);
                }
                return Some((message, locale));
            }
        }
        remember(&self.missing, key);
        None
    }

    /// Whether any table in the chain has `key`. Does not count as a
    /// lookup for the reports.
    #[must_use]
    pub fn has(&self, key: &str) -> bool {
        self.chain.iter().any(|locale| {
            self.tables
                .get(locale)
                .is_some_and(|table| table.contains_key(key))
        })
    }

    /// The text for `key`, for a message that takes no arguments.
    ///
    /// A key found in no table gives the key itself, so the gap is
    /// visible on screen and the key can be searched for. A message that
    /// does take arguments gives its pattern as written; use
    /// [`format`](Self::format) for those.
    #[must_use]
    pub fn text<'s>(&'s self, key: &'s str) -> Cow<'s, str> {
        let Some((message, _)) = self.find(key) else {
            return Cow::Borrowed(key);
        };
        let text = message.plain_text().unwrap_or_else(|| message.source());
        match self.pseudo {
            Some(pseudo) => {
                let mut out = String::new();
                pseudo::pseudo_localize(text, pseudo, &mut out);
                Cow::Owned(out)
            }
            None => Cow::Borrowed(text),
        }
    }

    /// Append the message for `key`, formatted with `args` for the
    /// active locale, to `out`. A key found in no table appends the key
    /// itself.
    ///
    /// Plural and ordinal forms follow the language of the table that
    /// served the text — an English fallback text is pluralised by the
    /// English rule, whatever the active locale — because the forms in a
    /// pattern are its own language's. Numbers are written with the
    /// **active** locale's separators, the player's way of reading them.
    pub fn format_into(&self, key: &str, args: &[(&str, Arg<'_>)], out: &mut String) {
        match self.find(key) {
            Some((message, language)) => {
                message.format_in(&self.locale, language, args, self.pseudo, out);
            }
            None => out.push_str(key),
        }
    }

    /// The message for `key`, formatted with `args`, as a new string.
    #[must_use]
    pub fn format(&self, key: &str, args: &[(&str, Arg<'_>)]) -> String {
        let mut out = String::new();
        self.format_into(key, args, &mut out);
        out
    }

    /// Keys that were looked up and found in no table of the chain,
    /// sorted. Cleared by [`clear_reports`](Self::clear_reports) and by
    /// a locale switch.
    #[must_use]
    pub fn missing(&self) -> Vec<String> {
        drain(&self.missing)
    }

    /// Keys that were looked up and served by the fallback language
    /// because the active locale has no text for them, sorted.
    #[must_use]
    pub fn fallbacks_used(&self) -> Vec<String> {
        drain(&self.fallbacks)
    }

    /// Forget every reported key.
    pub fn clear_reports(&self) {
        for set in [&self.missing, &self.fallbacks] {
            set.lock().unwrap_or_else(PoisonError::into_inner).clear();
        }
    }

    /// Every key the fallback language has that `locale` (with its
    /// parents) does not, sorted: the translator's to-do list, without
    /// having to visit every screen.
    #[must_use]
    pub fn untranslated(&self, locale: &Locale) -> Vec<String> {
        let own: Vec<&HashMap<String, Message>> =
            core::iter::successors(Some(*locale), Locale::parent)
                .filter_map(|candidate| self.tables.get(&candidate))
                .collect();
        let mut keys: Vec<String> = self
            .tables
            .get(&self.fallback)
            .into_iter()
            .flat_map(HashMap::keys)
            .filter(|key| !own.iter().any(|table| table.contains_key(*key)))
            .cloned()
            .collect();
        keys.sort_unstable();
        keys
    }

    /// How many texts `locale` has of its own (parents not counted).
    #[must_use]
    pub fn len(&self, locale: &Locale) -> usize {
        self.tables.get(locale).map_or(0, HashMap::len)
    }

    /// Whether no table has been loaded at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tables.values().all(HashMap::is_empty)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use renew_csv::CsvError;

    fn locale(tag: &str) -> Locale {
        Locale::parse(tag).expect("a valid tag")
    }

    const TABLE: &str = "\
key,en,tr,#note,de
# a comment line
menu.play,Play,Oyna,main menu,Spielen
menu.quit,Quit,Çıkış,,
items,\"{count, plural, one {# item} other {# items}}\",\"{count, plural, other {# eşya}}\",,
greeting,\"Hello, {name}!\",\"Merhaba, {name}!\",,\"Hallo, {name}!\"
empty,\"\",,,
,ignored,row,,
broken,\"{unclosed\",,,
only.en,English only,,,
";

    fn loaded() -> Localizer {
        let mut localizer = Localizer::new(Locale::EN);
        let summary = localizer.load_csv(TABLE.as_bytes()).expect("a valid table");
        assert_eq!(summary.added, 7 + 4 + 2);
        assert_eq!(summary.invalid.len(), 1);
        assert_eq!(summary.invalid[0].key, "broken");
        localizer
    }

    #[test]
    fn lookups_follow_the_fallback_chain_and_report_what_is_missing() {
        // One catalogue is shared by everything that draws text.
        fn shareable<T: Send + Sync>(_: &T) {}
        let mut localizer = loaded();
        shareable(&localizer);
        assert_eq!(
            localizer.locales(),
            [locale("de"), locale("en"), locale("tr")]
        );
        assert_eq!(localizer.text("menu.play"), "Play");
        let before = localizer.revision();

        localizer.set_locale(locale("tr-TR"));
        assert!(localizer.revision() > before, "interfaces must refresh");
        assert_eq!(
            localizer.chain(),
            [locale("tr-TR"), locale("tr"), locale("en")]
        );
        assert_eq!(localizer.text("menu.play"), "Oyna");
        assert_eq!(localizer.text("menu.quit"), "Çıkış");
        assert_eq!(
            localizer.format("greeting", &[("name", "Ayşe".into())]),
            "Merhaba, Ayşe!"
        );
        assert_eq!(localizer.format("items", &[("count", 3.into())]), "3 eşya");
        // Served from English, and reported as such.
        assert_eq!(localizer.text("only.en"), "English only");
        assert_eq!(localizer.text("no.such.key"), "no.such.key");
        assert_eq!(localizer.format("also.missing", &[]), "also.missing");
        assert_eq!(localizer.fallbacks_used(), ["only.en"]);
        assert_eq!(localizer.missing(), ["also.missing", "no.such.key"]);
        assert!(localizer.has("menu.play") && !localizer.has("no.such.key"));
        assert_eq!(
            localizer.untranslated(&locale("tr")),
            ["broken", "empty", "only.en"]
        );
        assert_eq!(
            localizer.untranslated(&locale("en-GB")),
            Vec::<String>::new()
        );

        // German has some texts; the rest fall back to English.
        localizer.set_locale(locale("de"));
        assert!(
            localizer.missing().is_empty(),
            "a locale switch clears the reports"
        );
        assert_eq!(localizer.text("menu.play"), "Spielen");
        assert_eq!(localizer.text("menu.quit"), "Quit");
        assert_eq!(localizer.format("items", &[("count", 1.into())]), "1 item");
        // An explicitly empty text is a text; a malformed pattern is
        // shown literally.
        localizer.set_locale(Locale::EN);
        assert_eq!(localizer.text("empty"), "");
        assert_eq!(localizer.text("broken"), "{unclosed");

        assert_eq!(
            localizer.best_match(&[locale("ja"), locale("tr-CY"), locale("en")]),
            Some(locale("tr-CY"))
        );
        assert_eq!(localizer.best_match(&[locale("ja")]), None);
    }

    #[test]
    fn json_tables_flatten_and_pseudo_mode_marks_every_string() {
        let mut localizer = Localizer::new(Locale::EN);
        let summary = localizer
            .load_json(
                Locale::EN,
                br#"{
                  // main menu
                  "menu": { "play": "Play", "options": { "audio": "Audio" } },
                  "score": "Score: {points, number}",
                }"#,
            )
            .expect("a valid table");
        assert_eq!((summary.added, summary.replaced), (3, 0));
        assert_eq!(localizer.text("menu.options.audio"), "Audio");
        let revision = localizer.revision();
        let both = localizer
            .load_json_locales(
                br#"{"en": {"menu": {"play": "Start"}}, "fr": {"menu": {"play": "Jouer"}}}"#,
            )
            .expect("two locales");
        assert_eq!((both.added, both.replaced), (1, 1));
        assert!(localizer.revision() > revision);
        assert_eq!(localizer.text("menu.play"), "Start");
        localizer.set_locale(locale("fr-BE"));
        assert_eq!(localizer.text("menu.play"), "Jouer");
        assert_eq!(
            localizer.format("score", &[("points", 12_345.into())]),
            "Score: 12\u{202f}345"
        );

        let revision = localizer.revision();
        localizer.set_pseudo(Some(Pseudo::default()));
        assert!(localizer.revision() > revision);
        assert_eq!(localizer.text("menu.play"), "[Ĵôûéŕ ~ô]");
        // The argument is left alone; the text around it is not.
        assert_eq!(
            localizer.format("score", &[("points", 7.into())]),
            "[Šçôŕé: 7 ~ô]"
        );
        localizer.set_pseudo(None);
        assert_eq!(localizer.text("menu.play"), "Jouer");

        assert!(matches!(
            localizer.load_json(Locale::EN, b"[1]"),
            Err(L10nError::InvalidTable { .. })
        ));
        assert!(matches!(
            localizer.load_json(Locale::EN, br#"{"a": 1}"#),
            Err(L10nError::InvalidTable { .. })
        ));
        assert!(matches!(
            localizer.load_json(Locale::EN, b"{"),
            Err(L10nError::Json(_))
        ));
        assert!(matches!(
            localizer.load_csv(b"key,en,klingon!\n"),
            Err(L10nError::InvalidLocale { .. })
        ));
        assert!(matches!(
            localizer.load_csv(b"key\nx\n"),
            Err(L10nError::InvalidTable { .. })
        ));
        assert!(localizer.insert(Locale::EN, "bad", "{").is_err());
        assert_eq!(localizer.insert(Locale::EN, "menu.play", "Go"), Ok(true));
    }

    #[test]
    fn fallback_text_is_pluralised_by_its_own_language() {
        let mut localizer = Localizer::new(Locale::EN);
        localizer
            .insert(
                Locale::EN,
                "items",
                "{count, plural, one {# item} other {# items}}",
            )
            .unwrap();
        localizer
            .insert(
                Locale::EN,
                "place",
                "{n, selectordinal, one {#st} two {#nd} few {#rd} other {#th}}",
            )
            .unwrap();
        let russian = Locale::parse("ru").unwrap();
        localizer
            .insert(
                russian,
                "own",
                "{count, plural, one {# предмет} few {# предмета} many {# предметов} other {# предмета}}",
            )
            .unwrap();
        for tag in ["ru", "ja", "fr", "tr", "pl", "ar"] {
            localizer.set_locale(Locale::parse(tag).unwrap());
            for (count, expected) in [
                (0, "0 items"),
                (1, "1 item"),
                (21, "21 items"),
                (101, "101 items"),
            ] {
                assert_eq!(
                    localizer.format("items", &[("count", count.into())]),
                    expected,
                    "{tag}"
                );
            }
            for (n, expected) in [
                (1, "1st"),
                (2, "2nd"),
                (3, "3rd"),
                (11, "11th"),
                (22, "22nd"),
            ] {
                assert_eq!(
                    localizer.format("place", &[("n", n.into())]),
                    expected,
                    "{tag}"
                );
            }
        }
        // A text in the active language follows that language's rule.
        localizer.set_locale(russian);
        assert_eq!(
            localizer.format("own", &[("count", 21.into())]),
            "21 предмет"
        );
        assert_eq!(
            localizer.format("own", &[("count", 5.into())]),
            "5 предметов"
        );
    }

    #[test]
    fn a_table_that_fails_changes_nothing_and_spreadsheet_output_loads() {
        let mut localizer = Localizer::new(Locale::EN);
        let before = localizer.revision();
        assert!(matches!(
            localizer.load_json(Locale::EN, br#"{"a": "A", "b": 1}"#),
            Err(L10nError::InvalidTable { .. })
        ));
        assert!(!localizer.has("a"), "nothing of a failed table is kept");
        assert_eq!(localizer.revision(), before, "and nothing changed");

        // A stray quote in an unquoted cell, a column with no header, a
        // second column for one locale, a short row.
        let table = b"key,en,,EN,tr\nquote,He said \"hi\",x,Ignored,Merhaba\nshort,Short\n";
        let summary = localizer.load_csv(table).unwrap();
        assert_eq!(summary.added, 3);
        assert_eq!(summary.notes.len(), 3, "{:?}", summary.notes);
        assert!(localizer.revision() > before);
        assert_eq!(localizer.text("quote"), "He said \"hi\"");
        assert_eq!(localizer.text("short"), "Short");
        localizer.set_locale(Locale::parse("tr").unwrap());
        assert_eq!(localizer.text("quote"), "Merhaba");
    }

    #[test]
    fn a_damaged_string_table_is_refused_not_read_around() {
        let mut localizer = Localizer::new(Locale::EN);
        localizer.load_csv(b"key,en\nkept,Kept\n").unwrap();
        let before = localizer.revision();
        // The reviewer's table: an unterminated quote on line 3 would
        // make menu.title the rest of the file and drop three rows.
        let unterminated = b"key,en,tr\nmenu.play,Play,Oyna\nmenu.title,\"Title,Ba\xC5\x9Fl\xC4\xB1k\nmenu.quit,Quit,\xC3\x87\xC4\xB1k\nmenu.load,Load,Y\xC3\xBCkle\nmenu.save,Save,Kaydet\n";
        assert!(matches!(
            localizer.load_csv(unterminated),
            Err(L10nError::Csv(CsvError::UnterminatedQuote { line: 3 }))
        ));
        // A table saved in an 8-bit Turkish code page: "Çıkış" as
        // 0xC7 0xFD 0x6B 0xFD 0xFE.
        let legacy = b"key,en,tr\nmenu.play,Play,Oyna\nmenu.quit,Quit,\xC7\xFDk\xFD\xFE\n";
        assert!(matches!(
            localizer.load_csv(legacy),
            Err(L10nError::Csv(CsvError::InvalidUtf8 { line: 3, column: 3 }))
        ));
        // In the header too, before the columns are looked at.
        assert!(matches!(
            localizer.load_csv(b"key,\"en\ndone,Done\n"),
            Err(L10nError::Csv(CsvError::UnterminatedQuote { line: 1 }))
        ));
        assert!(
            !localizer.has("menu.play"),
            "nothing of a refused table is kept"
        );
        assert_eq!(localizer.revision(), before);
        assert_eq!(localizer.text("kept"), "Kept");
    }
}
