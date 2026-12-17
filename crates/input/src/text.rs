//! Bindings as text: what a settings file holds.
//!
//! One binding per line:
//!
//! ```text
//! # comment
//! gameplay/jump#0 = key:Space
//! gameplay/jump#1 = pad:South
//! gameplay/move#0 = axis2(key:KeyW, key:KeyS, key:KeyA, key:KeyD)
//! gameplay/save#0 = key:ControlLeft + key:KeyS
//! ```
//!
//! The left side is map, action and the binding's position; the right
//! side is its controls, with any modifiers first, or `none` for a
//! binding left unbound. Only controls are written: processors and
//! interactions belong to the game's code and stay there, so a file
//! written by one version of a game cannot change how a newer version's
//! stick feels.
//!
//! Map and action names may hold any character: `%`, `/`, `#`, `=`,
//! spaces and control characters are written as `%` and two hex digits
//! (`ui/menu` becomes `ui%2Fmenu`). A byte-order mark at the start of the
//! text is ignored. A line naming a control this build does not know
//! (written by a newer build) is skipped like a line naming an action
//! this game does not have.

use core::fmt;
use core::fmt::Write as _;

use crate::bind::Source;
use crate::control::Control;
use crate::system::{BindingRef, Input};

/// What loading a binding file did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LoadReport {
    /// Lines applied to a binding.
    pub applied: usize,
    /// Well-formed lines that matched nothing: a map, action or position
    /// this game does not have, a source of a different shape than the
    /// binding, or a control name this build does not know. A file from
    /// another version of the game produces these, and the rest of it
    /// still loads.
    pub skipped: usize,
}

/// What is wrong with a line of a binding file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindingTextFault {
    /// No `=` between the binding and its controls.
    MissingEquals,
    /// The left side is not `map/action#position`.
    BadTarget,
    /// A control or a source shape that cannot be read.
    BadSource,
    /// More than two modifiers.
    TooManyModifiers,
}

/// A line of a binding file that cannot be read. Nothing was applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BindingTextError {
    /// The line, counting from one.
    pub line: usize,
    /// What is wrong with it.
    pub fault: BindingTextFault,
}

impl fmt::Display for BindingTextError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let what = match self.fault {
            BindingTextFault::MissingEquals => "has no '=' between the binding and its controls",
            BindingTextFault::BadTarget => "does not name a binding as map/action#position",
            BindingTextFault::BadSource => "names a control that cannot be read",
            BindingTextFault::TooManyModifiers => "has more than two modifiers",
        };
        write!(f, "binding file line {} {what}", self.line)
    }
}

impl std::error::Error for BindingTextError {}

/// One parsed line.
struct Entry {
    map: String,
    action: String,
    index: u16,
    /// `None` when the line names a control this build does not know.
    controls: Option<([Option<Control>; 2], Source)>,
}

/// Whether a character is written escaped in a name.
const fn reserved(ch: char) -> bool {
    matches!(ch, '%' | '/' | '#' | '=' | '+') || ch.is_whitespace() || ch.is_control()
}

/// A map or action name as a binding file spells it.
fn escape(name: &str, out: &mut String) {
    for ch in name.chars() {
        if reserved(ch) {
            let mut bytes = [0u8; 4];
            for byte in ch.encode_utf8(&mut bytes).bytes() {
                let _ = write!(out, "%{byte:02X}");
            }
        } else {
            out.push(ch);
        }
    }
}

/// A name as written back to what it was. `None` for a malformed escape.
fn unescape(text: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((&first, tail)) = rest.split_first() {
        if first == b'%' {
            let (hex, after) = tail.split_first_chunk::<2>()?;
            let hex = core::str::from_utf8(hex).ok()?;
            bytes.push(u8::from_str_radix(hex, 16).ok()?);
            rest = after;
        } else {
            bytes.push(first);
            rest = tail;
        }
    }
    String::from_utf8(bytes).ok()
}

/// Whether `text` has the shape of a control's text form, whether or not
/// this build knows the name: `family:Name` in letters, digits and a few
/// marks.
fn control_shaped(text: &str) -> bool {
    let word = |part: &str| {
        !part.is_empty()
            && part
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '+' | '-'))
    };
    text == "none"
        || text
            .split_once(':')
            .is_some_and(|(family, name)| word(family) && word(name))
}

/// Whether `text` has the shape of a source's text form, whether or not
/// this build knows its control names or its shape: one control, or
/// `shape(control, ...)` with a lowercase shape name — so a file from a
/// build with a source shape this one lacks loses that line only.
fn source_shaped(text: &str) -> bool {
    let text = text.trim();
    let composite = text
        .split_once('(')
        .and_then(|(shape, rest)| Some((shape, rest.strip_suffix(')')?)))
        .is_some_and(|(shape, items)| {
            let count = items.split(',').count();
            // The shapes this build knows keep their arity; an unknown
            // one may have any.
            let arity = match shape {
                "axis1" | "pair" => count == 2,
                "axis2" => count == 4,
                _ => true,
            };
            arity
                && !shape.is_empty()
                && shape
                    .chars()
                    .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit())
                && items.split(',').map(str::trim).all(control_shaped)
        });
    composite || control_shaped(text)
}

fn parse_line(line: &str) -> Result<Entry, BindingTextFault> {
    let (target, controls) = line
        .split_once('=')
        .ok_or(BindingTextFault::MissingEquals)?;
    let (path, index) = target
        .trim()
        .rsplit_once('#')
        .ok_or(BindingTextFault::BadTarget)?;
    let (map, action) = path.split_once('/').ok_or(BindingTextFault::BadTarget)?;
    let index = index.parse().map_err(|_| BindingTextFault::BadTarget)?;
    // An empty map or action name is a name like any other (`add_map("")`
    // is allowed, and its bindings are written `/action#0`), so it reads
    // back rather than refusing the whole file.
    let map = unescape(map).ok_or(BindingTextFault::BadTarget)?;
    let action = unescape(action).ok_or(BindingTextFault::BadTarget)?;
    // Modifiers first, the source last, joined by " + ".
    let mut pieces: Vec<&str> = controls.split(" + ").map(str::trim).collect();
    let last = pieces.pop().ok_or(BindingTextFault::BadSource)?;
    let shaped = source_shaped(last) && pieces.iter().all(|piece| control_shaped(piece));
    if pieces.len() > 2 {
        // More modifiers than this build reads: passed over if the line
        // is otherwise well formed, as an unknown control name is.
        return if shaped {
            Ok(Entry {
                map,
                action,
                index,
                controls: None,
            })
        } else {
            Err(BindingTextFault::TooManyModifiers)
        };
    }
    let mut modifiers = [None, None];
    let mut known = true;
    for (slot, piece) in modifiers.iter_mut().zip(pieces) {
        *slot = Control::parse(piece);
        known &= slot.is_some();
    }
    let source = Source::parse(last);
    let controls = match source {
        Some(source) if known => Some((modifiers, source)),
        // Well-formed, but naming a control this build does not know.
        _ if shaped => None,
        _ => return Err(BindingTextFault::BadSource),
    };
    Ok(Entry {
        map,
        action,
        index,
        controls,
    })
}

impl Input {
    /// Every binding as text, one per line, in map, action and binding
    /// order — the same text every time for the same bindings.
    #[must_use]
    pub fn save_bindings(&self) -> String {
        self.write_bindings(false)
    }

    /// Only the bindings that differ from their defaults, as text. What
    /// a settings file should hold: defaults that change in a later
    /// version of the game then reach players who never touched them.
    #[must_use]
    pub fn save_changed_bindings(&self) -> String {
        self.write_bindings(true)
    }

    fn write_bindings(&self, changed_only: bool) -> String {
        let mut text = String::new();
        for map in &self.maps {
            for id in &map.actions {
                let Some(action) = self.actions.get(usize::from(id.0)) else {
                    continue;
                };
                for (slot, index) in action.bindings.iter().zip(0u16..) {
                    let binding = BindingRef { action: *id, index };
                    if changed_only && self.is_default(binding) {
                        continue;
                    }
                    escape(&map.name, &mut text);
                    text.push('/');
                    escape(&action.name, &mut text);
                    // Writing to a `String` cannot fail.
                    let _ = write!(text, "#{index} = ");
                    for modifier in slot.bind.modifiers.iter().flatten() {
                        let _ = write!(text, "{modifier} + ");
                    }
                    let _ = writeln!(text, "{}", slot.bind.source);
                }
            }
        }
        text
    }

    /// Apply a binding file. Blank lines and lines starting with `#` are
    /// ignored, as is a byte-order mark at the start.
    ///
    /// The whole text is read before anything changes, so a file with a
    /// line that cannot be read changes nothing. Lines that are
    /// well-formed but match no binding here are counted and passed over.
    ///
    /// # Errors
    ///
    /// The first line that cannot be read.
    pub fn load_bindings(&mut self, text: &str) -> Result<LoadReport, BindingTextError> {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let mut entries = Vec::new();
        for (line, number) in text.lines().zip(1usize..) {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            entries.push(parse_line(line).map_err(|fault| BindingTextError {
                line: number,
                fault,
            })?);
        }
        let mut report = LoadReport::default();
        for entry in entries {
            let Some((modifiers, source)) = entry.controls else {
                report.skipped += 1;
                continue;
            };
            let slot = self
                .find_map(&entry.map)
                .and_then(|map| self.find_action(map, &entry.action))
                .map(|action| BindingRef {
                    action,
                    index: entry.index,
                })
                .and_then(|binding| self.slot_mut(binding))
                .filter(|slot| slot.bind.source.same_shape(&source));
            if let Some(slot) = slot {
                slot.bind.source = source;
                slot.bind.modifiers = modifiers;
                report.applied += 1;
            } else {
                report.skipped += 1;
            }
        }
        Ok(report)
    }
}
