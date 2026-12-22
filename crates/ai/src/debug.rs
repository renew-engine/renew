//! A flat, reusable snapshot of what an agent is thinking, for tools to show.

use core::fmt;

use renew_fixed::Fixed;

use crate::Status;

/// What a [`DebugLine`] describes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DebugKind {
    /// A behaviour tree node.
    Node,
    /// A utility option (with its score).
    Option,
    /// A state machine state.
    State,
    /// A planner goal.
    Goal,
    /// A step of a plan.
    Step,
    /// A remembered percept (with its threat or awareness).
    Percept,
    /// A coordination token or slot.
    Token,
    /// A blackboard key.
    Key,
    /// An environment query item (with its score).
    Item,
}

impl DebugKind {
    const fn label(self) -> &'static str {
        match self {
            DebugKind::Node => "node",
            DebugKind::Option => "option",
            DebugKind::State => "state",
            DebugKind::Goal => "goal",
            DebugKind::Step => "step",
            DebugKind::Percept => "percept",
            DebugKind::Token => "token",
            DebugKind::Key => "key",
            DebugKind::Item => "item",
        }
    }
}

/// One line of a snapshot: an item, how deep it sits, whether it is active, and a value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DebugLine {
    /// Nesting depth (0 = top level).
    pub depth: u16,
    /// What the line describes.
    pub kind: DebugKind,
    /// The item's index in its structure (node, option, state, step or entity bits).
    pub id: u64,
    /// True for items on the active path, the chosen option, the current step.
    pub active: bool,
    /// The item's last result, when it has one.
    pub status: Option<Status>,
    /// A score, a cost, a threat or an awareness level; zero when not meaningful.
    pub value: Fixed,
    name_start: u32,
    name_len: u32,
}

/// A list of [`DebugLine`]s with their names, filled by the `inspect` methods of the decision
/// structures. Reuse one snapshot: [`DebugSnapshot::clear`] keeps its storage.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DebugSnapshot {
    lines: Vec<DebugLine>,
    text: String,
}

impl DebugSnapshot {
    /// An empty snapshot.
    #[must_use]
    pub fn new() -> Self {
        DebugSnapshot::default()
    }

    /// Forget every line, keeping the storage.
    pub fn clear(&mut self) {
        self.lines.clear();
        self.text.clear();
    }

    /// Append a line.
    #[allow(clippy::too_many_arguments)]
    pub fn push(
        &mut self,
        depth: u16,
        kind: DebugKind,
        id: u64,
        active: bool,
        status: Option<Status>,
        value: Fixed,
        name: &str,
    ) {
        let name_start = self.text.len() as u32;
        self.text.push_str(name);
        self.lines.push(DebugLine {
            depth,
            kind,
            id,
            active,
            status,
            value,
            name_start,
            name_len: name.len() as u32,
        });
    }

    /// Append a line whose name is formatted in place (no temporary string).
    #[allow(clippy::too_many_arguments)]
    pub fn push_fmt(
        &mut self,
        depth: u16,
        kind: DebugKind,
        id: u64,
        active: bool,
        status: Option<Status>,
        value: Fixed,
        name: fmt::Arguments<'_>,
    ) {
        let name_start = self.text.len();
        // Writing into a String cannot fail.
        let _ = fmt::Write::write_fmt(&mut self.text, name);
        let name_len = self.text.len() - name_start;
        self.lines.push(DebugLine {
            depth,
            kind,
            id,
            active,
            status,
            value,
            name_start: name_start as u32,
            name_len: name_len as u32,
        });
    }

    /// The lines, in the order they were pushed.
    #[must_use]
    pub fn lines(&self) -> &[DebugLine] {
        &self.lines
    }

    /// The name recorded with `line`.
    #[must_use]
    pub fn name(&self, line: &DebugLine) -> &str {
        let start = line.name_start as usize;
        self.text
            .get(start..start + line.name_len as usize)
            .unwrap_or("")
    }

    /// Lines paired with their names.
    pub fn iter(&self) -> impl Iterator<Item = (&DebugLine, &str)> {
        self.lines.iter().map(|l| (l, self.name(l)))
    }

    /// The number of lines.
    #[must_use]
    pub fn len(&self) -> usize {
        self.lines.len()
    }

    /// True when there are no lines.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }
}

impl fmt::Display for DebugSnapshot {
    /// One line per item: indentation, `*` when active, kind, id, name, status and value.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (line, name) in self.iter() {
            for _ in 0..line.depth {
                f.write_str("  ")?;
            }
            let mark = if line.active { '*' } else { ' ' };
            write!(f, "{mark} {} {} {name}", line.kind.label(), line.id)?;
            if let Some(s) = line.status {
                write!(f, " [{s:?}]")?;
            }
            if line.value != Fixed::ZERO {
                // Whole and thousandths, from the raw Q16 bits: no float in a simulation crate.
                let raw = line.value.to_bits();
                let sign = if raw < 0 { "-" } else { "" };
                let abs = raw.unsigned_abs();
                let whole = abs >> 16;
                let milli = ((abs & 0xFFFF) * 1000 + 0x8000) >> 16;
                let (whole, milli) = if milli == 1000 {
                    (whole + 1, 0)
                } else {
                    (whole, milli)
                };
                write!(f, " = {sign}{whole}.{milli:03}")?;
            }
            f.write_str("\n")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_writes_names_and_values() {
        let mut s = DebugSnapshot::new();
        s.push(
            0,
            DebugKind::Node,
            0,
            true,
            Some(Status::Running),
            Fixed::ZERO,
            "root",
        );
        s.push(
            1,
            DebugKind::Option,
            3,
            false,
            None,
            Fixed::from_ratio(-3, 2),
            "flee",
        );
        let text = s.to_string();
        assert_eq!(
            text,
            "* node 0 root [Running]\n    option 3 flee = -1.500\n"
        );
        assert_eq!(s.name(&s.lines()[1]), "flee");
        s.clear();
        assert!(s.is_empty());
    }

    #[test]
    fn rounded_value_carries_into_whole_part() {
        let mut s = DebugSnapshot::new();
        for kind in [DebugKind::Token, DebugKind::Percept, DebugKind::Item] {
            s.push(
                0,
                kind,
                0,
                false,
                None,
                Fixed::ONE - Fixed::from_bits(1),
                "edge",
            );
        }
        assert_eq!(s.len(), 3);
        let description = s.to_string();
        for name in ["token", "percept", "item"] {
            assert!(description.contains(&format!("{name} 0 edge = 1.000")));
        }
    }
}
