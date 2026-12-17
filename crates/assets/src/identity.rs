//! Stable identity: asset ids that survive renames, the manifest that
//! maps them to paths and dependencies, and the cache of processed
//! artefacts.

use core::fmt::{self, Write as _};
use core::sync::atomic::{AtomicU64, Ordering};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use renew_asset::fnv1a64;

use crate::error::{AssetError, BoxedError};
use crate::path::normalize;
use crate::source::lock;

/// A stable 64-bit identity for an asset, independent of its path.
///
/// Content refers to other content by id, and the [`Manifest`] says where
/// each id currently lives — so moving or renaming a file changes one
/// manifest line and no references. Ids are either assigned by a tool or
/// derived from the path the asset first had.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AssetId(pub u64);

impl AssetId {
    /// The id derived from a virtual path (normalised first).
    #[must_use]
    pub fn from_path(path: &str) -> Self {
        Self(fnv1a64(normalize(path).as_bytes()))
    }

    /// Parse the sixteen-hex-digit form [`fmt::Display`] writes.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        hex16(text).map(Self)
    }
}

/// Exactly sixteen hexadecimal digits as a number — nothing else: no
/// sign, no prefix, no spaces.
fn hex16(text: &str) -> Option<u64> {
    (text.len() == 16 && text.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| u64::from_str_radix(text, 16).ok())
        .flatten()
}

impl fmt::Display for AssetId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:016x}", self.0)
    }
}

/// What the manifest records about one asset.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManifestEntry {
    /// Where the asset lives now, as a normalised virtual path.
    pub path: String,
    /// FNV-1a-64 of the source file when the entry was written; 0 when
    /// not recorded.
    pub content_hash: u64,
    /// The assets this one needs, by id.
    pub dependencies: Vec<AssetId>,
    /// Free-form labels for loading sets of assets together (`level-1`,
    /// `ui`, `preload`), sorted and without repeats.
    pub tags: Vec<String>,
}

/// The map between stable ids and paths, with each asset's dependencies.
///
/// Iteration and the text form are ordered by id, so the same content
/// always serialises to the same bytes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Manifest {
    by_id: BTreeMap<AssetId, ManifestEntry>,
    by_path: BTreeMap<String, AssetId>,
}

/// The first line of the text form.
const MANIFEST_HEADER: &str = "renew-manifest 1";

impl Manifest {
    /// An empty manifest.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// How many assets are recorded.
    #[must_use]
    pub fn len(&self) -> usize {
        self.by_id.len()
    }

    /// Whether nothing is recorded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.by_id.is_empty()
    }

    /// Record that `id` lives at `path` and needs `dependencies`. An
    /// existing entry with the same id or the same path is replaced.
    pub fn insert(&mut self, id: AssetId, path: &str, dependencies: &[AssetId]) {
        let path = normalize(path);
        if let Some(previous) = self.by_path.get(&path).copied()
            && previous != id
        {
            self.by_id.remove(&previous);
        }
        if let Some(old) = self.by_id.get(&id) {
            self.by_path.remove(&old.path);
        }
        self.by_path.insert(path.clone(), id);
        self.by_id.insert(
            id,
            ManifestEntry {
                path,
                content_hash: 0,
                dependencies: dependencies.to_vec(),
                tags: Vec::new(),
            },
        );
    }

    /// Take every entry of `other`, replacing entries here that share an
    /// id or a path with one of them — how a patch's or a mod's manifest
    /// is laid over the base game's.
    pub fn merge(&mut self, other: &Self) {
        for (id, entry) in &other.by_id {
            self.insert(*id, &entry.path, &entry.dependencies);
            self.set_content_hash(*id, entry.content_hash);
            for tag in &entry.tags {
                self.add_tag(*id, tag);
            }
        }
    }

    /// Label `id` with `tag`. Returns whether `id` exists.
    pub fn add_tag(&mut self, id: AssetId, tag: &str) -> bool {
        let Some(entry) = self.by_id.get_mut(&id) else {
            return false;
        };
        let tag = tag.trim();
        if let Err(position) = entry.tags.binary_search_by(|have| have.as_str().cmp(tag)) {
            entry.tags.insert(position, tag.to_string());
        }
        true
    }

    /// The labels on `id`, sorted.
    #[must_use]
    pub fn tags(&self, id: AssetId) -> &[String] {
        self.by_id
            .get(&id)
            .map_or(&[], |entry| entry.tags.as_slice())
    }

    /// Every asset labelled `tag`, in id order.
    #[must_use]
    pub fn tagged(&self, tag: &str) -> Vec<AssetId> {
        self.by_id
            .iter()
            .filter(|(_, entry)| entry.tags.iter().any(|have| have == tag))
            .map(|(id, _)| *id)
            .collect()
    }

    /// The id of the asset at `path`, assigning one when it has none: the
    /// id derived from the path, or — when a renamed asset already holds
    /// that id — the next free derived id.
    pub fn assign(&mut self, path: &str) -> AssetId {
        let path = normalize(path);
        if let Some(id) = self.by_path.get(&path) {
            return *id;
        }
        let mut id = AssetId::from_path(&path);
        let mut salt = 0u32;
        while self.by_id.contains_key(&id) {
            salt += 1;
            id = AssetId(fnv1a64(format!("{path}\u{0}{salt}").as_bytes()));
        }
        self.insert(id, &path, &[]);
        id
    }

    /// Move the asset at `old_path` to `new_path`, keeping its id and
    /// dependencies. Returns whether there was such an asset.
    pub fn rename(&mut self, old_path: &str, new_path: &str) -> bool {
        let Some(id) = self.by_path.remove(&normalize(old_path)) else {
            return false;
        };
        let new_path = normalize(new_path);
        if let Some(displaced) = self.by_path.insert(new_path.clone(), id)
            && displaced != id
        {
            self.by_id.remove(&displaced);
        }
        self.by_id
            .get_mut(&id)
            .into_iter()
            .for_each(|entry| entry.path.clone_from(&new_path));
        true
    }

    /// Forget `id`. Returns its entry when there was one.
    pub fn remove(&mut self, id: AssetId) -> Option<ManifestEntry> {
        let entry = self.by_id.remove(&id)?;
        self.by_path.remove(&entry.path);
        Some(entry)
    }

    /// Replace the dependency list of `id`. Returns whether `id` exists.
    pub fn set_dependencies(&mut self, id: AssetId, dependencies: &[AssetId]) -> bool {
        self.by_id
            .get_mut(&id)
            .map(|entry| entry.dependencies = dependencies.to_vec())
            .is_some()
    }

    /// Record the source content hash of `id`. Returns whether `id` exists.
    pub fn set_content_hash(&mut self, id: AssetId, content_hash: u64) -> bool {
        self.by_id
            .get_mut(&id)
            .map(|entry| entry.content_hash = content_hash)
            .is_some()
    }

    /// The whole entry for `id`.
    #[must_use]
    pub fn entry(&self, id: AssetId) -> Option<&ManifestEntry> {
        self.by_id.get(&id)
    }

    /// Where `id` lives now.
    #[must_use]
    pub fn path_of(&self, id: AssetId) -> Option<&str> {
        self.by_id.get(&id).map(|entry| entry.path.as_str())
    }

    /// The id of the asset at `path`.
    #[must_use]
    pub fn id_of(&self, path: &str) -> Option<AssetId> {
        self.by_path.get(&normalize(path)).copied()
    }

    /// The assets `id` needs directly.
    #[must_use]
    pub fn dependencies(&self, id: AssetId) -> &[AssetId] {
        self.by_id
            .get(&id)
            .map_or(&[], |entry| entry.dependencies.as_slice())
    }

    /// Everything `id` needs, directly or through other assets, in id
    /// order. Cycles are tolerated; `id` itself is not included.
    #[must_use]
    pub fn transitive_dependencies(&self, id: AssetId) -> Vec<AssetId> {
        let mut seen = BTreeSet::new();
        let mut pending = vec![id];
        while let Some(next) = pending.pop() {
            for dependency in self.dependencies(next) {
                if *dependency != id && seen.insert(*dependency) {
                    pending.push(*dependency);
                }
            }
        }
        seen.into_iter().collect()
    }

    /// The assets that list `id` as a direct dependency, in id order.
    #[must_use]
    pub fn dependents(&self, id: AssetId) -> Vec<AssetId> {
        self.by_id
            .iter()
            .filter(|(_, entry)| entry.dependencies.contains(&id))
            .map(|(dependent, _)| *dependent)
            .collect()
    }

    /// Every entry, in id order.
    pub fn iter(&self) -> impl Iterator<Item = (AssetId, &ManifestEntry)> {
        self.by_id.iter().map(|(id, entry)| (*id, entry))
    }

    /// The text form: a header line, then for each asset in id order
    /// `asset <id> <content-hash> <path>` followed by one `dep <id>` line
    /// per dependency and one `tag <name>` line per tag.
    #[must_use]
    pub fn to_text(&self) -> String {
        let mut text = String::from(MANIFEST_HEADER);
        text.push('\n');
        for (id, entry) in &self.by_id {
            // Writing to a `String` cannot fail.
            let _ = writeln!(
                text,
                "asset {id} {:016x} {}",
                entry.content_hash, entry.path
            );
            for dependency in &entry.dependencies {
                let _ = writeln!(text, "dep {dependency}");
            }
            for tag in &entry.tags {
                let _ = writeln!(text, "tag {tag}");
            }
        }
        text
    }

    /// Parse the text form. Blank lines and lines starting with `#` are
    /// ignored.
    ///
    /// # Errors
    ///
    /// [`AssetError::Manifest`] with the line number and what was wrong.
    pub fn parse(text: &str) -> Result<Self, AssetError> {
        let bad = |line: usize, detail: &str| AssetError::Manifest {
            line: line + 1,
            detail: detail.to_string(),
        };
        let mut manifest = Self::new();
        let mut current: Option<AssetId> = None;
        let mut seen_header = false;
        for (number, raw) in text.lines().enumerate() {
            let line = raw.trim_end_matches('\r');
            if line.trim().is_empty() || line.starts_with('#') {
                continue;
            }
            if !seen_header {
                if line != MANIFEST_HEADER {
                    return Err(bad(number, "expected the header `renew-manifest 1`"));
                }
                seen_header = true;
                continue;
            }
            if let Some(rest) = line.strip_prefix("asset ") {
                let mut fields = rest.splitn(3, ' ');
                let id = fields
                    .next()
                    .and_then(AssetId::parse)
                    .ok_or_else(|| bad(number, "expected a 16-digit hexadecimal asset id"))?;
                let content_hash = fields
                    .next()
                    .and_then(hex16)
                    .ok_or_else(|| bad(number, "expected a 16-digit hexadecimal content hash"))?;
                let path = fields
                    .next()
                    .filter(|path| !normalize(path).is_empty())
                    .ok_or_else(|| bad(number, "expected a path after the content hash"))?;
                if manifest.by_id.contains_key(&id) {
                    return Err(bad(number, "this asset id appears twice"));
                }
                if manifest.id_of(path).is_some() {
                    return Err(bad(number, "this path appears twice"));
                }
                manifest.insert(id, path, &[]);
                manifest.set_content_hash(id, content_hash);
                current = Some(id);
            } else if let Some(rest) = line.strip_prefix("dep ") {
                let dependency = AssetId::parse(rest.trim())
                    .ok_or_else(|| bad(number, "expected a 16-digit hexadecimal asset id"))?;
                let owner =
                    current.ok_or_else(|| bad(number, "a `dep` line before any `asset` line"))?;
                manifest
                    .by_id
                    .get_mut(&owner)
                    .into_iter()
                    .for_each(|entry| entry.dependencies.push(dependency));
            } else if let Some(rest) = line.strip_prefix("tag ") {
                let owner =
                    current.ok_or_else(|| bad(number, "a `tag` line before any `asset` line"))?;
                if rest.trim().is_empty() {
                    return Err(bad(number, "expected a tag name"));
                }
                manifest.add_tag(owner, rest);
            } else {
                return Err(bad(number, "expected `asset …`, `dep …` or `tag …`"));
            }
        }
        if !seen_header {
            return Err(bad(0, "the manifest is empty"));
        }
        Ok(manifest)
    }
}

/// What identifies one processed artefact: the source bytes it was made
/// from, the importer that made it, and that importer's version.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ArtifactKey {
    /// SHA-256 of the source bytes. A cryptographic digest, because a
    /// cache may be shared with content nobody vetted: with a weaker
    /// hash, a file built to collide would be served another file's
    /// artefact.
    pub content: [u8; 32],
    /// Length of the source bytes.
    pub content_len: u64,
    /// FNV-1a-64 of the importer's name.
    pub importer: u64,
    /// The importer's version: bump it and every artefact is rebuilt.
    pub version: u32,
}

impl ArtifactKey {
    /// The key for `source` processed by `importer` at `version`.
    #[must_use]
    pub fn new(source: &[u8], importer: &str, version: u32) -> Self {
        Self {
            content: sha256(source),
            content_len: source.len() as u64,
            importer: fnv1a64(importer.as_bytes()),
            version,
        }
    }
}

/// Lower-case hexadecimal of `bytes`.
fn hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        // Writing to a `String` cannot fail.
        let _ = write!(text, "{byte:02x}");
    }
    text
}

/// The SHA-256 round constants.
const SHA256_ROUND: [u32; 64] = [
    0x428a_2f98,
    0x7137_4491,
    0xb5c0_fbcf,
    0xe9b5_dba5,
    0x3956_c25b,
    0x59f1_11f1,
    0x923f_82a4,
    0xab1c_5ed5,
    0xd807_aa98,
    0x1283_5b01,
    0x2431_85be,
    0x550c_7dc3,
    0x72be_5d74,
    0x80de_b1fe,
    0x9bdc_06a7,
    0xc19b_f174,
    0xe49b_69c1,
    0xefbe_4786,
    0x0fc1_9dc6,
    0x240c_a1cc,
    0x2de9_2c6f,
    0x4a74_84aa,
    0x5cb0_a9dc,
    0x76f9_88da,
    0x983e_5152,
    0xa831_c66d,
    0xb003_27c8,
    0xbf59_7fc7,
    0xc6e0_0bf3,
    0xd5a7_9147,
    0x06ca_6351,
    0x1429_2967,
    0x27b7_0a85,
    0x2e1b_2138,
    0x4d2c_6dfc,
    0x5338_0d13,
    0x650a_7354,
    0x766a_0abb,
    0x81c2_c92e,
    0x9272_2c85,
    0xa2bf_e8a1,
    0xa81a_664b,
    0xc24b_8b70,
    0xc76c_51a3,
    0xd192_e819,
    0xd699_0624,
    0xf40e_3585,
    0x106a_a070,
    0x19a4_c116,
    0x1e37_6c08,
    0x2748_774c,
    0x34b0_bcb5,
    0x391c_0cb3,
    0x4ed8_aa4a,
    0x5b9c_ca4f,
    0x682e_6ff3,
    0x748f_82ee,
    0x78a5_636f,
    0x84c8_7814,
    0x8cc7_0208,
    0x90be_fffa,
    0xa450_6ceb,
    0xbef9_a3f7,
    0xc671_78f2,
];

/// Mix one 64-byte block into a SHA-256 state.
fn sha256_block(state: &mut [u32; 8], block: &[u8; 64]) {
    let mut schedule = [0u32; 64];
    for (word, bytes) in schedule.iter_mut().zip(block.as_chunks::<4>().0) {
        *word = u32::from_be_bytes(*bytes);
    }
    for t in 16..64 {
        let s0 = schedule[t - 15].rotate_right(7)
            ^ schedule[t - 15].rotate_right(18)
            ^ (schedule[t - 15] >> 3);
        let s1 = schedule[t - 2].rotate_right(17)
            ^ schedule[t - 2].rotate_right(19)
            ^ (schedule[t - 2] >> 10);
        schedule[t] = schedule[t - 16]
            .wrapping_add(s0)
            .wrapping_add(schedule[t - 7])
            .wrapping_add(s1);
    }
    let mut v = *state;
    for (round, word) in SHA256_ROUND.iter().zip(schedule) {
        let big1 = v[4].rotate_right(6) ^ v[4].rotate_right(11) ^ v[4].rotate_right(25);
        let choose = (v[4] & v[5]) ^ (!v[4] & v[6]);
        let first = v[7]
            .wrapping_add(big1)
            .wrapping_add(choose)
            .wrapping_add(*round)
            .wrapping_add(word);
        let big0 = v[0].rotate_right(2) ^ v[0].rotate_right(13) ^ v[0].rotate_right(22);
        let majority = (v[0] & v[1]) ^ (v[0] & v[2]) ^ (v[1] & v[2]);
        let second = big0.wrapping_add(majority);
        v = [
            first.wrapping_add(second),
            v[0],
            v[1],
            v[2],
            v[3].wrapping_add(first),
            v[4],
            v[5],
            v[6],
        ];
    }
    for (total, word) in state.iter_mut().zip(v) {
        *total = total.wrapping_add(word);
    }
}

/// SHA-256 of `data`, as FIPS 180-4 defines it.
fn sha256(data: &[u8]) -> [u8; 32] {
    let mut state: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];
    let (blocks, rest) = data.as_chunks::<64>();
    for block in blocks {
        sha256_block(&mut state, block);
    }
    // The tail: the message's last bytes, a single 1 bit, zeros, and the
    // message length in bits, filling one or two more blocks.
    let mut tail = [[0u8; 64]; 2];
    let flat = tail.as_flattened_mut();
    flat[..rest.len()].copy_from_slice(rest);
    flat[rest.len()] = 0x80;
    let tail_blocks = if rest.len() < 56 { 1 } else { 2 };
    let bits = (data.len() as u64).wrapping_mul(8);
    let end = tail_blocks * 64;
    flat[end - 8..end].copy_from_slice(&bits.to_be_bytes());
    for block in &tail[..tail_blocks] {
        sha256_block(&mut state, block);
    }
    let mut digest = [0u8; 32];
    for (bytes, word) in digest.as_chunks_mut::<4>().0.iter_mut().zip(state) {
        *bytes = word.to_be_bytes();
    }
    digest
}

/// Where a cache keeps its artefacts.
#[derive(Debug)]
enum Store {
    Memory(Mutex<MemoryArtifacts>),
    Directory(PathBuf),
}

/// The artefacts of an in-memory cache, each with when it was stored
/// (a counter), so that pruning removes the oldest first.
#[derive(Debug, Default)]
struct MemoryArtifacts {
    stored: BTreeMap<ArtifactKey, (u64, Arc<[u8]>)>,
    next: u64,
}

/// A cache of processed artefacts, so an expensive import (transcoding,
/// baking, building acceleration data) runs once per source content and
/// importer version rather than once per launch.
///
/// Safe to share between threads; loaders reach it through
/// `LoadContext::cached`.
#[derive(Debug)]
pub struct ArtifactCache {
    store: Store,
    hits: AtomicU64,
    misses: AtomicU64,
}

impl ArtifactCache {
    /// A cache that lives in memory and dies with the process.
    #[must_use]
    pub fn in_memory() -> Self {
        Self {
            store: Store::Memory(Mutex::new(MemoryArtifacts::default())),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
        }
    }

    /// A cache stored as files under `directory`, which is created on
    /// first write. Each artefact is written to a temporary file and
    /// renamed into place, and carries its own hash, so a crash or a
    /// damaged file reads as a miss rather than as wrong data.
    #[must_use]
    pub fn directory(directory: impl Into<PathBuf>) -> Self {
        Self {
            store: Store::Directory(directory.into()),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
        }
    }

    /// How many lookups found an artefact.
    #[must_use]
    pub fn hits(&self) -> u64 {
        self.hits.load(Ordering::Relaxed)
    }

    /// How many lookups found nothing.
    #[must_use]
    pub fn misses(&self) -> u64 {
        self.misses.load(Ordering::Relaxed)
    }

    /// The file an artefact is stored in, for a directory cache.
    fn file(directory: &std::path::Path, key: &ArtifactKey) -> PathBuf {
        directory
            .join(format!("{:016x}-v{}", key.importer, key.version))
            .join(format!("{}-{:x}.bin", hex(&key.content), key.content_len))
    }

    /// Bring the cache down to at most `max_bytes` of artefacts by
    /// removing the least recently stored first — by modification time
    /// for a directory cache — (`0` empties it). Nothing does this
    /// automatically: call it at start-up or from a tool. Returns how
    /// many artefacts were removed.
    ///
    /// # Errors
    ///
    /// [`AssetError::Io`] naming the directory or file that could not
    /// be listed or removed.
    pub fn prune(&self, max_bytes: u64) -> Result<usize, AssetError> {
        match &self.store {
            Store::Memory(map) => {
                let mut map = lock(map);
                let mut total: u64 = map
                    .stored
                    .values()
                    .map(|(_, bytes)| bytes.len() as u64)
                    .sum();
                let mut by_age: Vec<(u64, ArtifactKey)> = map
                    .stored
                    .iter()
                    .map(|(key, (stored, _))| (*stored, *key))
                    .collect();
                by_age.sort_unstable();
                let mut removed = 0;
                for (_, key) in by_age {
                    if total <= max_bytes {
                        break;
                    }
                    let freed = map.stored.remove(&key).map_or(0, |(_, bytes)| bytes.len());
                    total = total.saturating_sub(freed as u64);
                    removed += 1;
                }
                Ok(removed)
            }
            Store::Directory(directory) => {
                use renew_platform::fs;
                let io = |error: fs::FsError| AssetError::Io {
                    detail: format!("pruning the artefact cache failed: {error}"),
                };
                if !fs::is_dir(directory) {
                    return Ok(0);
                }
                // Artefacts sit two levels down: importer folder, file.
                let mut files: Vec<fs::WalkEntry> = fs::walk_dir(directory, 2)
                    .map_err(io)?
                    .into_iter()
                    .filter(|entry| !entry.is_dir)
                    .collect();
                files.sort_by_key(|entry| entry.modified_ns);
                let mut total: u64 = files.iter().map(|entry| entry.len).sum();
                let mut removed = 0;
                for entry in files {
                    if total <= max_bytes {
                        break;
                    }
                    fs::remove_file_if_exists(&entry.path).map_err(io)?;
                    total = total.saturating_sub(entry.len);
                    removed += 1;
                }
                Ok(removed)
            }
        }
    }

    /// The artefact stored under `key`, if any.
    #[must_use]
    pub fn get(&self, key: &ArtifactKey) -> Option<Vec<u8>> {
        let found = match &self.store {
            Store::Memory(map) => lock(map).stored.get(key).map(|(_, bytes)| bytes.to_vec()),
            Store::Directory(directory) => renew_platform::fs::read(&Self::file(directory, key))
                .ok()
                .and_then(|file| {
                    let (recorded, payload) = file.split_first_chunk::<8>()?;
                    (u64::from_le_bytes(*recorded) == fnv1a64(payload)).then(|| payload.to_vec())
                }),
        };
        let counter = if found.is_some() {
            &self.hits
        } else {
            &self.misses
        };
        counter.fetch_add(1, Ordering::Relaxed);
        found
    }

    /// Store `artifact` under `key`, replacing any previous one.
    ///
    /// # Errors
    ///
    /// [`AssetError::Io`] naming the file when a directory cache cannot
    /// be written.
    pub fn put(&self, key: &ArtifactKey, artifact: &[u8]) -> Result<(), AssetError> {
        match &self.store {
            Store::Memory(map) => {
                let mut map = lock(map);
                map.next += 1;
                let stored = map.next;
                map.stored.insert(*key, (stored, Arc::from(artifact)));
                Ok(())
            }
            Store::Directory(directory) => {
                let file = Self::file(directory, key);
                let io = |error: renew_platform::fs::FsError| AssetError::Io {
                    detail: format!("writing the artefact cache failed: {error}"),
                };
                let folder = file.parent().unwrap_or(directory);
                renew_platform::fs::create_dir_all(folder).map_err(io)?;
                let mut contents = Vec::with_capacity(artifact.len() + 8);
                contents.extend_from_slice(&fnv1a64(artifact).to_le_bytes());
                contents.extend_from_slice(artifact);
                renew_platform::fs::write_atomic(&file, &contents).map_err(io)
            }
        }
    }

    /// The artefact for `key`, building and storing it on a miss. A cache
    /// that cannot be written is reported through diagnostics and does
    /// not fail the build.
    ///
    /// # Errors
    ///
    /// Whatever `build` returns.
    pub fn get_or_build(
        &self,
        key: &ArtifactKey,
        build: impl FnOnce() -> Result<Vec<u8>, BoxedError>,
    ) -> Result<Vec<u8>, BoxedError> {
        if let Some(found) = self.get(key) {
            return Ok(found);
        }
        let artifact = build()?;
        if let Err(error) = self.put(key, &artifact) {
            renew_diag::warn!(target: "renew-assets", "{error}");
        }
        Ok(artifact)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_id_survives_a_rename_and_derived_ids_do_not_collide() {
        let mut manifest = Manifest::new();
        let hero = manifest.assign("characters/hero.mesh");
        assert_eq!(hero, AssetId::from_path("characters\\hero.mesh"));
        assert!(manifest.rename("characters/hero.mesh", "actors/hero.mesh"));
        assert_eq!(manifest.path_of(hero), Some("actors/hero.mesh"));
        assert_eq!(manifest.id_of("characters/hero.mesh"), None);

        // A new file at the old path derives the same id, which is taken.
        let newcomer = manifest.assign("characters/hero.mesh");
        assert_ne!(newcomer, hero);
        assert_eq!(manifest.assign("characters/hero.mesh"), newcomer);
        assert_eq!(manifest.len(), 2);

        // A patch's manifest moves one asset and adds another.
        let mut patch = Manifest::new();
        patch.insert(hero, "patched/hero.mesh", &[newcomer]);
        let extra = patch.assign("patched/extra.mesh");
        manifest.merge(&patch);
        assert_eq!(manifest.len(), 3);
        assert_eq!(manifest.path_of(hero), Some("patched/hero.mesh"));
        assert_eq!(manifest.id_of("actors/hero.mesh"), None);
        assert_eq!(manifest.dependencies(hero), [newcomer]);
        assert!(manifest.path_of(extra).is_some());
    }

    #[test]
    fn the_text_form_round_trips_with_dependencies() {
        let mut manifest = Manifest::new();
        let texture = manifest.assign("tex/a b.png");
        let other = manifest.assign("tex/c.png");
        let material = manifest.assign("mat/m.mat");
        manifest.set_dependencies(material, &[texture, other]);
        manifest.set_dependencies(texture, &[material]);
        manifest.set_content_hash(texture, 0xdead_beef);
        manifest.add_tag(texture, "level 1");
        manifest.add_tag(texture, "common");
        manifest.add_tag(texture, "common");
        manifest.add_tag(other, "common");

        let text = manifest.to_text();
        let parsed = Manifest::parse(&text).expect("parse");
        assert_eq!(parsed, manifest);
        assert_eq!(parsed.to_text(), text);
        assert_eq!(parsed.path_of(texture), Some("tex/a b.png"));
        assert_eq!(parsed.dependents(texture), vec![material]);
        assert_eq!(parsed.tags(texture), ["common", "level 1"]);
        let mut common = vec![texture, other];
        common.sort();
        assert_eq!(parsed.tagged("common"), common);
        let mut expected = vec![texture, other];
        expected.sort();
        assert_eq!(parsed.transitive_dependencies(material), expected);
    }

    #[test]
    fn a_bad_manifest_names_the_line() {
        let text = "renew-manifest 1\nasset 0000000000000001 0000000000000000 a\ndep zz\n";
        let error = Manifest::parse(text).unwrap_err();
        assert!(
            matches!(error, AssetError::Manifest { line: 3, .. }),
            "{error:?}"
        );
        assert!(Manifest::parse("").is_err());
        assert!(Manifest::parse("something else\n").is_err());
    }

    #[test]
    fn the_content_digest_matches_the_published_vectors() {
        assert_eq!(
            hex(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex(&sha256(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        // Every tail length around the one- and two-block boundary.
        let long = [b'a'; 200];
        let mut seen = std::collections::BTreeSet::new();
        for len in 50..=130 {
            assert!(seen.insert(sha256(&long[..len])), "length {len} repeats");
        }
        assert_eq!(
            hex(&sha256(&vec![b'a'; 1_000_000])),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
    }

    #[test]
    fn ids_parse_only_from_sixteen_hex_digits() {
        assert_eq!(AssetId::parse("00000000000000ff"), Some(AssetId(255)));
        assert_eq!(
            AssetId::parse(&AssetId(u64::MAX).to_string()),
            Some(AssetId(u64::MAX))
        );
        for bad in [
            "+00000000000000a",
            "-00000000000000a",
            "0x000000000000ff",
            "00000000000000f",
            "00000000000000 f",
            "",
        ] {
            assert_eq!(AssetId::parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_cache_prunes_down_to_a_size() {
        let cache = ArtifactCache::in_memory();
        for index in 0..10u8 {
            let key = ArtifactKey::new(&[index], "importer", 1);
            cache.put(&key, &[0u8; 100]).expect("put");
        }
        assert_eq!(cache.prune(450).expect("prune"), 6);
        // The oldest went first, whatever order their keys sort in.
        for index in 0..10u8 {
            let key = ArtifactKey::new(&[index], "importer", 1);
            assert_eq!(cache.get(&key).is_some(), index >= 6, "artefact {index}");
        }
        assert_eq!(cache.prune(450).expect("prune"), 0);
        assert_eq!(cache.prune(0).expect("prune"), 4);
    }

    #[test]
    fn the_cache_builds_once_per_content_and_version() {
        let cache = ArtifactCache::in_memory();
        let mut builds = 0;
        let mut import = |source: &[u8], version: u32| {
            let key = ArtifactKey::new(source, "mesh-importer", version);
            cache
                .get_or_build(&key, || {
                    builds += 1;
                    Ok(source.iter().rev().copied().collect())
                })
                .expect("build")
        };
        assert_eq!(import(b"abc", 1), b"cba");
        assert_eq!(import(b"abc", 1), b"cba");
        assert_eq!(import(b"abd", 1), b"dba");
        assert_eq!(import(b"abc", 2), b"cba");
        assert_eq!(builds, 3, "same content and version is built once");
        assert_eq!(cache.hits(), 1);
    }
}
