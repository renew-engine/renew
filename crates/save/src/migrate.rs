//! Bringing an old save up to the format the running build reads.
//!
//! Two kinds of step. A **section step** rewrites one section's bytes
//! from one version of its layout to a later one. A **file step** runs
//! once for a given application version and may do anything to the file
//! as a whole: add a section, split one, rename one.
//!
//! Steps chain: a section at version 1 with steps 1→2 and 2→4 arrives at
//! version 4. A save newer than the build is refused rather than
//! guessed at, and a version with no step leading onward is refused by
//! name rather than loaded half-converted.
//!
//! For file steps that means the chain must be unbroken from the file's
//! version onward: with steps 1→2 and 3→4, a file at version 2 is refused
//! with [`SaveError::NoFileMigration`], never stamped 4 without the 3→4
//! step. A release whose file layout did not change still needs a step
//! across it when later steps exist — register one that does nothing
//! (`|_| Ok(())`). Application versions after the last file step need
//! none.
//!
//! Steps are `Send + Sync`, so a `Migrations` can live in a shared
//! resource or move to a thread that loads saves.

use crate::container::SaveFile;
use crate::error::SaveError;

type SectionStep = Box<dyn Fn(&[u8]) -> Result<Vec<u8>, SaveError> + Send + Sync>;
type FileStep = Box<dyn Fn(&mut SaveFile) -> Result<(), SaveError> + Send + Sync>;

/// The migration steps an application knows.
#[derive(Default)]
pub struct Migrations {
    sections: Vec<(String, u32, u32, SectionStep)>,
    files: Vec<(u32, u32, FileStep)>,
}

impl core::fmt::Debug for Migrations {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Migrations")
            .field("section_steps", &self.sections.len())
            .field("file_steps", &self.files.len())
            .finish()
    }
}

impl Migrations {
    /// No steps.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a step that rewrites section `name` from layout version
    /// `from` to the later version `to`.
    ///
    /// # Errors
    ///
    /// [`SaveError::InvalidMigration`] unless `to` is greater than
    /// `from`.
    pub fn section(
        &mut self,
        name: &str,
        from: u32,
        to: u32,
        step: impl Fn(&[u8]) -> Result<Vec<u8>, SaveError> + Send + Sync + 'static,
    ) -> Result<&mut Self, SaveError> {
        if to <= from {
            return Err(SaveError::InvalidMigration { from, to });
        }
        self.sections
            .push((name.to_owned(), from, to, Box::new(step)));
        Ok(self)
    }

    /// Register a step that restructures a whole file written at
    /// application version `from`, leaving it at the later version `to`.
    ///
    /// # Errors
    ///
    /// [`SaveError::InvalidMigration`] unless `to` is greater than
    /// `from`.
    pub fn file(
        &mut self,
        from: u32,
        to: u32,
        step: impl Fn(&mut SaveFile) -> Result<(), SaveError> + Send + Sync + 'static,
    ) -> Result<&mut Self, SaveError> {
        if to <= from {
            return Err(SaveError::InvalidMigration { from, to });
        }
        self.files.push((from, to, Box::new(step)));
        Ok(self)
    }

    /// Bring `file` to application version `app_version`, and each
    /// section named in `wanted` to the layout version beside it.
    ///
    /// File steps run first, in order, for as long as one starts at the
    /// file's current version. If a registered file step that should
    /// still run (one starting at or after the file's version and before
    /// `app_version`) was not reached, the chain has a gap and the call
    /// fails with [`SaveError::NoFileMigration`]. Then every wanted
    /// section that is present is stepped up to its wanted version.
    /// Finally the file is marked as being at `app_version`. Answers
    /// whether anything changed.
    ///
    /// The file is modified in place; on an error it may have been
    /// partly migrated and must be discarded (the bytes it was parsed
    /// from are untouched).
    ///
    /// # Errors
    ///
    /// [`SaveError::NewerVersion`] or [`SaveError::NewerSection`] for a
    /// save written by a newer build, [`SaveError::NoFileMigration`] for
    /// a gap in the file steps, [`SaveError::NoMigration`] where no
    /// section step leads onward, and whatever a step itself returns.
    pub fn apply(
        &self,
        file: &mut SaveFile,
        app_version: u32,
        wanted: &[(&str, u32)],
    ) -> Result<bool, SaveError> {
        if file.app_version() > app_version {
            return Err(SaveError::NewerVersion {
                found: file.app_version(),
                supported: app_version,
            });
        }
        let mut changed = false;
        // Every step moves the version forward, so both loops end.
        while let Some((_, to, step)) = self
            .files
            .iter()
            .find(|(from, to, _)| *from == file.app_version() && *to <= app_version)
        {
            step(file)?;
            file.set_app_version(*to);
            changed = true;
        }
        // A step the loop should have reached and did not: the chain is
        // broken (or overshoots `app_version`). Stamping the file current
        // now would skip that step's restructuring for good.
        let reached = file.app_version();
        if self
            .files
            .iter()
            .any(|(from, _, _)| *from >= reached && *from < app_version)
        {
            return Err(SaveError::NoFileMigration {
                from: reached,
                to: app_version,
            });
        }
        for &(name, target) in wanted {
            // A wanted section the file does not have is left for the
            // caller's own `require` to report.
            while let Some(section) = file
                .section_mut(name)
                .filter(|section| section.version != target)
            {
                let current = section.version;
                if current > target {
                    return Err(SaveError::NewerSection {
                        name: name.to_owned(),
                        found: current,
                        supported: target,
                    });
                }
                let step = self
                    .sections
                    .iter()
                    .find(|(step_name, from, to, _)| {
                        step_name == name && *from == current && *to <= target
                    })
                    .ok_or_else(|| SaveError::NoMigration {
                        section: name.to_owned(),
                        from: current,
                        to: target,
                    })?;
                section.data = (step.3)(&section.data)?;
                section.version = step.2;
                // A step may change the record size; the new layout is
                // opaque until the writer says otherwise.
                section.stride = 1;
                changed = true;
            }
        }
        if file.app_version() != app_version {
            file.set_app_version(app_version);
            changed = true;
        }
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binary::{Reader, Writer};

    const TAG: [u8; 4] = *b"TEST";

    /// Version 1 of "player": a u16 of health. Version 2 widens it to
    /// u32. Version 3 appends a name.
    fn migrations() -> Migrations {
        let mut migrations = Migrations::new();
        migrations
            .section("player", 1, 2, |old| {
                let health = Reader::new(old).u16()?;
                let mut new = Writer::new();
                new.u32(u32::from(health));
                Ok(new.into_bytes())
            })
            .unwrap()
            .section("player", 2, 3, |old| {
                let mut new = Writer::from_vec(old.to_vec());
                new.str("unnamed");
                Ok(new.into_bytes())
            })
            .unwrap()
            .file(1, 2, |file| {
                file.rename("stats", "player")?;
                file.insert("options", 1, vec![1])
            })
            .unwrap();
        migrations
    }

    #[test]
    fn steps_chain_from_the_oldest_layout_to_the_newest() {
        let mut file = SaveFile::new(TAG, 1);
        file.insert("stats", 1, 250_u16.to_le_bytes().to_vec())
            .unwrap();
        let changed = migrations()
            .apply(
                &mut file,
                2,
                &[("player", 3), ("options", 1), ("absent", 9)],
            )
            .unwrap();
        assert!(changed);
        assert_eq!(file.app_version(), 2);
        let mut reader = file.reader("player").unwrap();
        assert_eq!(reader.u32().unwrap(), 250);
        assert_eq!(reader.str().unwrap(), "unnamed");
        assert_eq!(file.require("player").unwrap().version, 3);
        assert!(file.section("stats").is_none());
        assert_eq!(file.require("options").unwrap().data, [1]);

        // Already current: nothing to do.
        assert!(!migrations().apply(&mut file, 2, &[("player", 3)]).unwrap());
    }

    #[test]
    fn newer_saves_and_missing_steps_are_refused() {
        let mut newer = SaveFile::new(TAG, 9);
        assert!(matches!(
            migrations().apply(&mut newer, 2, &[]),
            Err(SaveError::NewerVersion {
                found: 9,
                supported: 2
            })
        ));
        let mut file = SaveFile::new(TAG, 2);
        file.insert("player", 7, vec![]).unwrap();
        assert!(matches!(
            migrations().apply(&mut file, 2, &[("player", 3)]),
            Err(SaveError::NewerSection {
                found: 7,
                supported: 3,
                ..
            })
        ));
        let mut gap = SaveFile::new(TAG, 2);
        gap.insert("world", 1, vec![]).unwrap();
        assert!(matches!(
            migrations().apply(&mut gap, 2, &[("world", 2)]),
            Err(SaveError::NoMigration { from: 1, to: 2, .. })
        ));
        // A step that cannot read its input fails the migration.
        // (The file steps above have no gap: 1→2 is the only one.)
        let mut short = SaveFile::new(TAG, 2);
        short.insert("player", 1, vec![1]).unwrap();
        assert!(matches!(
            migrations().apply(&mut short, 2, &[("player", 3)]),
            Err(SaveError::UnexpectedEnd { .. })
        ));
        assert!(matches!(
            Migrations::new().section("x", 2, 2, |old| Ok(old.to_vec())),
            Err(SaveError::InvalidMigration { from: 2, to: 2 })
        ));
    }

    #[test]
    fn a_gap_in_the_file_steps_is_refused_and_never_stamped_current() {
        let mut gapped = Migrations::new();
        gapped
            .file(1, 2, |file| file.insert("two", 1, vec![2]))
            .unwrap()
            .file(3, 4, |file| file.insert("four", 1, vec![4]))
            .unwrap();
        for start in [1, 2] {
            let mut file = SaveFile::new(TAG, start);
            assert!(
                matches!(
                    gapped.apply(&mut file, 4, &[]),
                    Err(SaveError::NoFileMigration { from: 2, to: 4 })
                ),
                "from {start}"
            );
            assert_eq!(file.app_version(), 2, "never stamped current");
        }
        // A file already past the gap, and a target before it, are fine.
        let mut three = SaveFile::new(TAG, 3);
        assert!(gapped.apply(&mut three, 4, &[]).unwrap());
        assert_eq!(three.require("four").unwrap().data, [4]);
        let mut one = SaveFile::new(TAG, 1);
        assert!(gapped.apply(&mut one, 2, &[]).unwrap());
        assert_eq!(one.app_version(), 2);
        // Versions after the last step need no steps.
        let mut four = SaveFile::new(TAG, 4);
        assert!(gapped.apply(&mut four, 9, &[]).unwrap());
        assert_eq!(four.app_version(), 9);
        // A no-op step bridges a release whose layout did not change.
        gapped.file(2, 3, |_| Ok(())).unwrap();
        let mut two = SaveFile::new(TAG, 2);
        assert!(gapped.apply(&mut two, 4, &[]).unwrap());
        assert_eq!((two.app_version(), two.require("four").is_ok()), (4, true));
        // A step that overshoots the wanted version is refused too.
        let mut overshoot = Migrations::new();
        overshoot.file(1, 5, |_| Ok(())).unwrap();
        let mut file = SaveFile::new(TAG, 1);
        assert!(matches!(
            overshoot.apply(&mut file, 3, &[]),
            Err(SaveError::NoFileMigration { from: 1, to: 3 })
        ));
    }

    #[test]
    fn migrations_can_move_between_threads() {
        fn shared<T: Send + Sync>(_: &T) {}
        shared(&migrations());
    }

    #[test]
    fn debug_shows_how_many_steps_are_registered() {
        let text = format!("{:?}", migrations());
        assert_eq!(text, "Migrations { section_steps: 2, file_steps: 1 }");
    }

    #[test]
    fn file_step_must_move_forward() {
        let mut migrations = Migrations::new();
        assert!(matches!(
            migrations.file(3, 3, |_| Ok(())),
            Err(SaveError::InvalidMigration { from: 3, to: 3 })
        ));
    }
}
