# renew-l10n

Optional crate in [renew 0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0) · [Source](https://github.com/renew-engine/renew/tree/v0.3.0/crates/l10n) · [All crates](https://github.com/renew-engine/renew/tree/main/crates) · [Guide](https://renew-engine.github.io/renew/)

Localised text: string tables, fallback chains, plurals and argument
formatting. It looks up and formats the text a player reads, in their
language.

**At a glance**

- Locale tags, fallback chains and message patterns with arguments
- CLDR plural and ordinal rules, number, compact-number and list formatting
- Case mapping that respects the locale, and right-to-left detection
- String tables loaded from CSV or JSON, and pseudo-localisation for testing layouts

## What exists

- **`Locale`** — `language[-Script][-REGION]` tags (`en`, `tr-TR`,
  `zh-Hant-TW`), parsed from any common spelling, and the fallback chain
  a lookup follows: `tr-TR`, then `tr`, then the fallback language.
- **`Message`** — a pattern parsed once and formatted many times:

  ```text
  Hello, {name}!
  {0} of {1}
  {points, number}   {ratio, number, percent}   {n, number, integer}
  {count, plural, =0 {No items} one {# item} other {# items}}
  {place, selectordinal, one {#st} two {#nd} few {#rd} other {#th}}
  {gender, select, female {She} male {He} other {They}}
  ```

  This is the ICU `MessageFormat` subset: arguments by name or position,
  plural forms with exact matches and `offset:`, ordinals, selections,
  nesting, and apostrophe quoting.
- **Plural rules** (`plural_category`, `ordinal_category`) by CLDR for
  English, Turkish, German, French, Spanish, Italian, Portuguese
  (Brazilian and European), Russian, Polish, Japanese, Korean, Chinese
  and Arabic, and also Ukrainian, Czech, Slovak, Romanian, Croatian,
  Serbian, Bosnian, Hebrew, Danish, Catalan, Hindi, Bengali, Persian,
  Vietnamese, Hungarian, Greek, Bulgarian, Norwegian, Azerbaijani, Thai,
  Indonesian and Malay. Dutch, Swedish, Finnish, Estonian and any
  language not listed use the English rule, which is also theirs.
  Ordinal rules for English, French, Italian, Swedish, Hungarian,
  Catalan, Malay, Vietnamese, Ukrainian, Romanian, Hindi, Bengali and
  Azerbaijani; every other language (Spanish, German, Turkish, Russian,
  Japanese, …) has one ordinal form.
- **Number formatting** (`format_integer`, `format_decimal`,
  `format_percent`) with each language's decimal mark, thousands
  separator, grouping threshold, minus sign and percent-sign placement,
  including the regional differences that matter (Swiss, Austrian,
  Canadian French, Latin American Spanish, European Portuguese).
- **Compact numbers** (`format_compact`, and `{n, number, compact}` in a
  message): `1.2K`, `3,4 Mn`, `1,2 Mio.`, `1.2` followed by the
  ten-thousand sign in Japanese and Chinese, each language's own short
  scale, for English, Turkish, German, French, Spanish, Italian,
  Portuguese, Russian, Polish, Japanese, Korean, Chinese and Arabic.
- **Case mapping** (`to_upper`, `to_lower`, `capitalize`) that keeps
  Turkish and Azerbaijani dotted and dotless i apart.
- **Lists** (`format_list`): "A, B, and C", "A, B ve C", "A、B和C", with
  an "or" form, and Spanish *y/e* and *o/u*.
- **Direction**: `Locale::is_right_to_left` tells an interface when to
  mirror its layout.
- **Language names**: `Locale::native_name` gives each language's name
  for itself (`Türkçe`, `日本語`) for a language menu.
- **`Localizer`** — tables for many locales loaded from CSV (one column
  per locale) or JSON (nested objects become dotted keys); the active
  locale; `best_match` against a player's preferred languages; reports of
  missing keys, of keys served by the fallback language, and of what a
  locale has not translated; pseudo-localisation; and a revision counter
  that changes whenever displayed text may have.

```rust
let mut text = Localizer::new(Locale::EN);
text.load_csv(table_bytes)?;                 // key,en,tr,de
text.set_locale(Locale::parse("tr-TR")?);
let label = text.text("menu.play");
let line = text.format("items", &[("count", 3.into())]);
if text.revision() != seen { /* re-lay-out */ }
```

## Contract

- Nothing panics and nothing reads a file: tables come in as bytes, and
  every malformed input is a named `L10nError`.
- **A lookup always produces text.** A key no table has yields the key
  itself and is recorded in `missing()`. A placeholder with no argument
  is written back as `{name}`. A malformed pattern in a table is loaded
  as literal text and listed in `LoadSummary::invalid`.
- Plural and ordinal categories are those of the language the text is
  written in: a text served by the fallback language is pluralised by
  the fallback language's rule (its forms are that language's).
  Separators are the *active* locale's — the player's way of reading
  numbers. A plural form the message does not supply falls back to
  `other`.
- A table loads completely or not at all: a table that fails changes
  nothing. CSV tables are read the way spreadsheets write them (stray
  quotes are text, short rows lack their last cells); empty and
  duplicate locale columns are skipped and listed in
  `LoadSummary::notes`. Damage is refused, naming the line: a quote
  that is never closed (it would swallow every row after it) and text
  that is not UTF-8 (a table saved in a legacy encoding).
- Numbers given as arguments are written with the locale's separators,
  as ICU does. Pass a number as text to show it digit for digit (a year,
  an identifier).
- An empty CSV cell means "not translated" and falls back; `""` is a text
  that is really empty.
- The locale in use is whatever was set on the `Localizer`; nothing reads
  the operating system's settings.

## What is not there

- Tables generated from CLDR's data files. The plural and ordinal
  rules, number conventions and list patterns are written by hand for
  the languages listed. They were compared with the published CLDR data
  when written, and the tests pin the results; they will not follow a
  later CLDR release by themselves.
- Dates, times, durations, currencies and units.
- Short scales (`format_compact`) for languages other than the thirteen
  listed above; those are written in full.
- Native digits (Arabic-Indic, Devanagari): every locale uses Western
  digits. Indian lakh/crore grouping.
- Ordering characters within a right-to-left line, shaping and line
  breaking: those belong to text layout.
- Grammatical case and gender agreement beyond what `select` expresses.
- Sorting text by a language's alphabet.
- Asking the operating system which languages the player prefers: that
  is the platform crate's to answer; `Localizer::best_match` takes the
  list.
- Importing gettext `.po` or XLIFF files; tables are CSV or JSON.
- Locale matching beyond parent fallback (no likely-subtag expansion:
  `zh-TW` does not find a `zh-Hant` table by itself).
- Case mapping for Lithuanian dot rules; Greek final sigma is handled by
  a simple end-of-word test.

## Manifest

`Cargo.toml` is authoritative for maturity, core status and dependencies.
Contract lints live in `clippy.toml`: clock reads, filesystem access and
thread spawning are rejected at lint time.

## Using renew-l10n 0.3.0

To use the tagged source, add this entry to your game's `Cargo.toml`.

```toml
[dependencies]
renew-l10n = { git = "https://github.com/renew-engine/renew", tag = "v0.3.0" }
```

From the engine checkout, run `cargo doc --no-deps -p renew-l10n --open` for the API reference.
This crate is at `bootstrap` maturity. Its API can change between releases.
