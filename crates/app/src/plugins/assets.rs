//! The asset server, polled by the framework.

use std::path::PathBuf;
use std::sync::Arc;

use renew_asset::PackCodec;
use renew_assets::{AssetServer, AssetServerConfig, DirectorySource, PackSource};

use crate::app::App;
use crate::config::RunMode;
use crate::error::AppError;
use crate::plugin::{Plugin, Stage};

/// Puts a `renew_assets::AssetServer` in the resources and applies its
/// finished loads at the start of every frame.
///
/// The server is created in the first start-up system, so every other
/// plugin's start-up system and the game's constructor can register
/// loaders and request assets:
/// `ctx.resources.require_mut::<AssetServer>()?.load::<Texture>("ui/logo.png")`.
///
/// **A run without a wall clock loads inline.** In a headless or capture
/// run the server is given no background threads unless a configuration
/// was set explicitly: loads then complete inside `update`, on the same
/// frame in every run, so when an asset arrives cannot make two runs
/// differ.
///
/// ```no_run
/// use renew_app::plugins::AssetsPlugin;
/// use renew_app::App;
///
/// App::new("game").plugin(AssetsPlugin::new().directory("game", "assets"));
/// ```
#[derive(Debug, Default)]
pub struct AssetsPlugin {
    config: Option<AssetServerConfig>,
    directories: Vec<(String, PathBuf)>,
    packs: Vec<(String, PathBuf)>,
}

/// The engine's LZ4 block format (`renew_save::lz4`) as a codec for
/// format-2 asset packs.
///
/// Pack with it: `PackOptions { codec: Some(&Lz4PackCodec), .. }`. Mount
/// with it: [`AssetsPlugin::pack`] registers it on every pack it mounts,
/// or `PackSource::open(path)?.with_codec(Arc::new(Lz4PackCodec))` by
/// hand.
///
/// Decompression trusts neither the stored bytes nor the length the
/// pack's index promises: memory grows with what actually decodes (at
/// most what `stored` can expand to), never with the promise, and a
/// block that decodes to any other length is refused.
#[derive(Debug, Clone, Copy, Default)]
pub struct Lz4PackCodec;

impl Lz4PackCodec {
    /// The id recorded with each entry this codec compressed (`"LZ4B"`).
    pub const ID: u32 = u32::from_le_bytes(*b"LZ4B");
}

impl PackCodec for Lz4PackCodec {
    fn id(&self) -> u32 {
        Self::ID
    }

    fn compress(&self, raw: &[u8]) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        renew_save::lz4::compress(raw, &mut out);
        // The pack keeps it only when it is smaller.
        Some(out)
    }

    fn decompress(&self, stored: &[u8], raw_len: usize) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        renew_save::lz4::decompress(stored, raw_len, &mut out).ok()?;
        Some(out)
    }
}

impl AssetsPlugin {
    /// The default server: background loading in a windowed run, inline
    /// loading otherwise; nothing mounted.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Use this configuration in every run mode.
    #[must_use]
    pub fn config(mut self, config: AssetServerConfig) -> Self {
        self.config = Some(config);
        self
    }

    /// Mount a directory at the root of the asset tree under `name`.
    /// Later mounts are searched first.
    #[must_use]
    pub fn directory(mut self, name: impl Into<String>, path: impl Into<PathBuf>) -> Self {
        self.directories.push((name.into(), path.into()));
        self
    }

    /// Mount an asset pack file at the root of the asset tree under
    /// `name`, able to read entries compressed with [`Lz4PackCodec`].
    /// Packs are searched after directories (a loose file overrides a
    /// packed one), later packs first. A pack that cannot be opened
    /// stops the run at start-up with an error naming it.
    #[must_use]
    pub fn pack(mut self, name: impl Into<String>, path: impl Into<PathBuf>) -> Self {
        self.packs.push((name.into(), path.into()));
        self
    }
}

impl Plugin for AssetsPlugin {
    fn name(&self) -> &'static str {
        "AssetsPlugin"
    }

    fn build(&self, app: &mut App) {
        let mut config = self.config.clone();
        let directories = self.directories.clone();
        let packs = self.packs.clone();
        // Ahead of every other start-up system: they register loaders.
        app.add_system_at(Stage::Startup, i32::MIN, "assets: start", move |ctx| {
            let config = config.take().unwrap_or_else(|| {
                if ctx.mode() == RunMode::Windowed {
                    AssetServerConfig::default()
                } else {
                    AssetServerConfig::inline()
                }
            });
            let server = AssetServer::new(config)
                .map_err(|error| AppError::game("starting the asset server", error))?;
            // Packs below directories: priorities are negative, later
            // packs higher.
            let below = i32::try_from(packs.len()).unwrap_or(i32::MAX);
            for (index, (name, path)) in packs.iter().enumerate() {
                let priority = i32::try_from(index)
                    .unwrap_or(i32::MAX)
                    .saturating_sub(below);
                let source = PackSource::open(path.clone())
                    .map_err(|error| {
                        AppError::game(format!("mounting the pack {}", path.display()), error)
                    })?
                    .with_codec(Arc::new(Lz4PackCodec));
                server.mount(name, "", priority, source);
            }
            for (priority, (name, path)) in directories.iter().enumerate() {
                let priority = i32::try_from(priority).unwrap_or(i32::MAX);
                server.mount(name, "", priority, DirectorySource::new(path.clone()));
            }
            ctx.resources.insert(server);
            Ok(())
        });
        // Ahead of everything else in the frame: what loaded since the
        // last frame is visible to all of this one.
        app.add_system_at(Stage::First, i32::MIN, "assets: update", |ctx| {
            if let Some(server) = ctx.resources.get_mut::<AssetServer>() {
                server.update();
            }
            Ok(())
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lz4_codec_round_trips_and_refuses_what_does_not_decode() {
        let codec = Lz4PackCodec;
        assert_eq!(codec.id(), u32::from_le_bytes(*b"LZ4B"));
        let raw: Vec<u8> = (0..20_000_u32)
            .map(|i| u8::try_from((i / 7) % 251).unwrap_or(0))
            .collect();
        let stored = codec.compress(&raw).unwrap();
        assert!(stored.len() < raw.len(), "repetitive data compresses");
        assert_eq!(
            codec.decompress(&stored, raw.len()).as_deref(),
            Some(&raw[..])
        );
        // A length the index lies about, either way, is refused.
        assert_eq!(codec.decompress(&stored, raw.len() - 1), None);
        assert_eq!(codec.decompress(&stored, raw.len() + 1), None);
        // A promise of 4 GiB from a few bytes is refused without
        // reserving it; damaged bytes are refused.
        assert_eq!(codec.decompress(&stored[..8], u32::MAX as usize), None);
        assert_eq!(codec.decompress(&[0xFF; 16], 64), None);
        let empty = codec.compress(&[]).unwrap();
        assert_eq!(codec.decompress(&empty, 0).as_deref(), Some(&[][..]));
    }

    fn started(mode: crate::RunMode) -> crate::runner::Runner<()> {
        let mut runner = App::new("assets-unit")
            .mode(mode)
            .plugin(AssetsPlugin::new())
            .into_runner(|_| Ok(()))
            .unwrap();
        runner.startup().unwrap();
        runner
    }

    #[test]
    fn a_windowed_run_loads_in_the_background_and_the_others_inline() {
        let windowed = started(crate::RunMode::Windowed);
        let server = windowed.ctx.resources.get::<AssetServer>().unwrap();
        assert!(server.config().background_threads > 0);
        let headless = started(crate::RunMode::Headless);
        let server = headless.ctx.resources.get::<AssetServer>().unwrap();
        assert_eq!(server.config().background_threads, 0);
    }

    #[test]
    fn a_game_that_removed_the_server_runs_on_without_it() {
        let mut runner = started(crate::RunMode::Headless);
        runner.ctx.resources.remove::<AssetServer>();
        let pacing = runner.begin_frame();
        runner.update_phase(pacing).unwrap();
        runner.finish_frame().unwrap();
        assert_eq!(runner.ctx.time.frame(), 1);
        assert!(!runner.ctx.resources.contains::<AssetServer>());
    }
}
