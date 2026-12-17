//! A save system as a game would use it, through the public API only:
//! settings, a versioned world save in slots, an autosave journal
//! between saves, a crash, and a later build that migrates the old save.

use renew_platform::fs;
use renew_save::binary::{Decode, Encode, Reader, Writer};
use renew_save::{
    Compression, Journal, Limits, Migrations, SaveBuilder, SaveError, SaveFile, Settings,
    SlotHealth, SlotMeta, SlotStore, Source,
};
use std::path::PathBuf;

const APP: [u8; 4] = *b"GAME";

/// A directory for one test, removed when it ends.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("renew-save-it-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Unit {
    id: u32,
    name: String,
    position: [i64; 2],
    health: u16,
}

impl Encode for Unit {
    fn encode(&self, writer: &mut Writer) {
        writer
            .put(&self.id)
            .put(&self.name)
            .put(&self.position)
            .put(&self.health);
    }
}

impl<'a> Decode<'a> for Unit {
    const MIN_BYTES: usize = 4 + 1 + 16 + 2;

    fn decode(reader: &mut Reader<'a>) -> Result<Self, SaveError> {
        Ok(Self {
            id: reader.get()?,
            name: reader.get()?,
            position: reader.get()?,
            health: reader.get()?,
        })
    }
}

fn units() -> Vec<Unit> {
    (0..500)
        .map(|id| Unit {
            id,
            name: format!("unit-{}", id % 7),
            position: [i64::from(id) * 65_536, -i64::from(id % 13) * 65_536],
            health: 100,
        })
        .collect()
}

/// The world as version 2 of the game writes it.
fn world_save(day: u32, units: &[Unit]) -> Result<SaveBuilder, SaveError> {
    let mut world = Writer::new();
    let record = world.begin_record();
    world.u32(day);
    world.str("northern marsh");
    world.end_record(record)?;

    let mut roster = Writer::new();
    roster.put(units);

    let mut save = SaveBuilder::new(APP, 2);
    save.section("world", 1, world.as_bytes(), Compression::Lz4)?;
    save.section("units", 1, roster.as_bytes(), Compression::Lz4High)?;
    Ok(save)
}

#[test]
fn settings_are_defined_in_code_changed_by_the_player_and_kept_on_disk() {
    let scratch = Scratch::new("settings");
    let path = scratch.0.join("config/settings.json");
    let define = || {
        let mut settings = Settings::new();
        settings
            .define_float("audio.volume", 0.8, 0.0, 1.0)
            .define_choice("language", "en", &["en", "tr"])
            .define("video.fullscreen", true);
        settings
    };
    let mut settings = define();
    settings.load(&path).expect("a missing file is fine");
    settings.set("language", "tr").expect("a valid choice");
    settings.set("audio.volume", 0.25).expect("in range");
    settings.save(&path).expect("settings are written");

    let mut next_run = define();
    let report = next_run.load(&path).expect("settings are read");
    assert_eq!(report.applied, 3);
    assert_eq!(next_run.text("language").expect("defined"), "tr");
    assert!(next_run.bool("video.fullscreen").expect("defined"));
    assert_eq!(next_run.take_changes(), ["audio.volume", "language"]);
}

#[test]
fn a_game_saves_crashes_and_recovers_what_was_completed() {
    let scratch = Scratch::new("crash");
    let slots = SlotStore::new(scratch.0.join("saves"), APP, 1);
    let roster = units();

    // Two saves into a rolling set of autosave slots.
    for day in [1, 2] {
        let slot = slots.rolling_slot("auto", 3).expect("a valid prefix");
        let label = format!("Day {day}");
        let meta = SlotMeta {
            metadata: label.as_bytes(),
            thumbnail: &[],
        };
        let save = world_save(day, &roster).expect("the save is built");
        slots.save(&slot, &meta, save).expect("the save is written");
    }
    let listed = slots.list().expect("the directory lists");
    assert_eq!(listed.len(), 2);
    assert!(listed.iter().all(|slot| slot.health == SlotHealth::Ok));
    let mut labels: Vec<&[u8]> = listed.iter().map(|slot| slot.metadata.as_slice()).collect();
    labels.sort_unstable();
    assert_eq!(labels, [&b"Day 1"[..], b"Day 2"]);

    // Between saves, what happens is journalled.
    let journal_path = scratch.0.join("saves/auto.journal");
    let (mut journal, replay) = Journal::open(&journal_path, APP).expect("a new journal");
    assert_eq!(replay.records, Vec::new());
    journal.append(1, b"unit 7 moved").expect("appended");
    journal.append(2, b"unit 9 fell").expect("appended");
    drop(journal);

    // The game dies while writing the next record, and its newest save
    // is cut short too.
    fs::append(&journal_path, &[0x55; 11]).expect("a torn tail");
    let newest = scratch.0.join("saves/auto-2.sav");
    let whole = fs::read(&newest).expect("the save exists");
    fs::write(&newest, &whole[..whole.len() / 3]).expect("truncated");

    // Next start: the journal gives back exactly what was completed,
    // and the damaged slot is refused rather than half loaded.
    let (_, replay) = Journal::open(&journal_path, APP).expect("the journal reopens");
    let events: Vec<&[u8]> = replay
        .records
        .iter()
        .map(|record| record.payload.as_slice())
        .collect();
    assert_eq!(events, [&b"unit 7 moved"[..], b"unit 9 fell"]);
    assert_eq!(replay.torn_bytes, 11);
    assert!(matches!(
        slots.load("auto-2"),
        Err(SaveError::NoValidCopy { .. })
    ));
    let damaged = slots
        .list()
        .expect("the directory lists")
        .into_iter()
        .find(|slot| slot.slot == "auto-2")
        .expect("a damaged slot is still listed");
    assert_eq!(damaged.health, SlotHealth::Corrupt);

    // The other slot loads exactly as written.
    let (file, source) = slots.load("auto-1").expect("an intact slot");
    assert_eq!(source, Source::Primary);
    let mut world = file
        .reader("world")
        .and_then(|mut section| section.record())
        .expect("the world record");
    assert_eq!(world.u32().expect("the day"), 1);
    assert_eq!(world.str().expect("the region"), "northern marsh");
    let loaded: Vec<Unit> = file
        .reader("units")
        .and_then(|mut section| section.get())
        .expect("the roster");
    assert_eq!(loaded, roster);
}

#[test]
fn a_later_build_upgrades_an_older_save_and_guards_it() {
    let scratch = Scratch::new("upgrade");
    let slots = SlotStore::new(&scratch.0, APP, 1);
    let roster = units();
    let old = world_save(4, &roster).expect("the save is built");
    slots
        .save("manual", &SlotMeta::default(), old)
        .expect("the save is written");

    // Version 3 stores health as u32 and adds a weather field to the
    // world record. It reads the version-2 save.
    let mut migrations = Migrations::new();
    migrations
        .section("units", 1, 2, |old| {
            let units: Vec<Unit> = Reader::new(old).get()?;
            let mut new = Writer::new();
            new.array_len(units.len());
            for unit in &units {
                new.put(&unit.id).put(&unit.name).put(&unit.position);
                new.u32(u32::from(unit.health));
            }
            Ok(new.into_bytes())
        })
        .expect("a forward step");
    let (mut upgraded, _) = slots.load("manual").expect("the old save loads");
    let changed = migrations
        .apply(&mut upgraded, 3, &[("units", 2), ("world", 1)])
        .expect("the save migrates");
    assert!(changed);
    assert_eq!(upgraded.app_version(), 3);
    let mut units_v2 = upgraded.reader("units").expect("the section");
    assert_eq!(units_v2.array_len(27).expect("the count"), 500);

    // The world record is older than this build's layout: the new field
    // is simply absent, and gets its default.
    let mut world = upgraded
        .reader("world")
        .and_then(|mut section| section.record())
        .expect("the world record");
    assert_eq!(world.u32().expect("the day"), 4);
    world.str().expect("the region");
    let weather = world.optional(Reader::u8).expect("no damage").unwrap_or(0);
    assert_eq!(weather, 0);

    // The upgraded file encodes and parses back equal.
    let bytes = upgraded.encode(Compression::Lz4).expect("it encodes");
    let reread = SaveFile::parse(&bytes, &Limits::default()).expect("it parses");
    assert_eq!(reread, upgraded);

    // Written back to its slot, it cannot be replaced by a save from the
    // older build without the player's say-so.
    let meta = SlotMeta {
        metadata: b"Day 4, upgraded",
        thumbnail: &[],
    };
    slots
        .save_file("manual", &meta, &upgraded, Compression::Lz4)
        .expect("the upgraded save is written");
    let relisted = slots.list().expect("the directory lists");
    assert_eq!(relisted.len(), 1);
    assert_eq!(relisted[0].metadata, b"Day 4, upgraded");
    assert_eq!(relisted[0].app_version, 3);
    let older = world_save(9, &roster).expect("the save is built");
    assert!(matches!(
        slots.save("manual", &SlotMeta::default(), older),
        Err(SaveError::NewerVersion {
            found: 3,
            supported: 2
        })
    ));
    let older = world_save(9, &roster).expect("the save is built");
    slots
        .overwrite("manual", &SlotMeta::default(), older)
        .expect("an explicit overwrite goes through");
    let (replaced, source) = slots.load("manual").expect("the slot loads");
    assert_eq!((replaced.app_version(), source), (2, Source::Primary));
}
