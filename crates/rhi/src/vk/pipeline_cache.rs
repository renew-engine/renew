//! The device's pipeline cache: what the driver compiled for the
//! pipelines created so far, as bytes an application can keep between
//! runs so the next run does not compile them again.
//!
//! The driver's bytes travel inside this crate's own envelope: a magic
//! number, a version, the payload's length and a 64-bit hash of it. Data
//! offered back is treated as untrusted — the envelope must be whole and
//! the hash must match, and the driver's own header inside it must name
//! this adapter and driver build — before the driver sees a byte.

use ash::vk;

use crate::vk::device::{Device, DeviceShared};

/// The length of the header every pipeline cache blob starts with: its
/// own length, a version, the vendor and device ids, and the cache UUID.
const HEADER_BYTES: usize = 16 + vk::UUID_SIZE;

/// The envelope's first bytes.
const MAGIC: [u8; 8] = *b"RNWPCACH";
/// The envelope's layout version.
const ENVELOPE_VERSION: u32 = 1;
/// Magic, version, payload length, payload hash.
const ENVELOPE_BYTES: usize = 8 + 4 + 8 + 8;

/// FNV-1a over `bytes`, 64 bits: enough to tell a damaged file from a
/// whole one (it is not a defence against a forged one).
fn hash(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |state, &byte| {
        (state ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// The driver's bytes inside the envelope.
pub(crate) fn wrap(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(ENVELOPE_BYTES + payload.len());
    out.extend_from_slice(&MAGIC);
    out.extend_from_slice(&ENVELOPE_VERSION.to_le_bytes());
    out.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    out.extend_from_slice(&hash(payload).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

/// The payload of an envelope that is whole and undamaged: right magic
/// and version, exactly as many bytes as it says, and the hash it says.
pub(crate) fn unwrap(data: &[u8]) -> Option<&[u8]> {
    let payload = data.get(ENVELOPE_BYTES..)?;
    let word = |at: usize| -> Option<[u8; 8]> { data.get(at..at + 8)?.try_into().ok() };
    let version: [u8; 4] = data.get(8..12)?.try_into().ok()?;
    let whole = data.get(..8)? == MAGIC
        && u32::from_le_bytes(version) == ENVELOPE_VERSION
        && u64::from_le_bytes(word(12)?) == payload.len() as u64
        && u64::from_le_bytes(word(20)?) == hash(payload);
    whole.then_some(payload)
}

/// Whether `data` starts with a version-one cache header written by the
/// adapter and driver build identified by the three other arguments.
pub(crate) fn header_matches(
    data: &[u8],
    vendor: u32,
    device: u32,
    uuid: &[u8; vk::UUID_SIZE],
) -> bool {
    let word = |at: usize| {
        data.get(at..at + 4)
            .and_then(|bytes| <[u8; 4]>::try_from(bytes).ok())
            .map(u32::from_le_bytes)
    };
    data.len() >= HEADER_BYTES
        && word(0) == u32::try_from(HEADER_BYTES).ok()
        && word(4) == Some(vk::PipelineCacheHeaderVersion::ONE.as_raw().cast_unsigned())
        && word(8) == Some(vendor)
        && word(12) == Some(device)
        && data.get(16..HEADER_BYTES) == Some(uuid.as_slice())
}

impl DeviceShared {
    /// The device's pipeline cache, created empty on first use. Null
    /// when it could not be created — pipelines then build without one.
    pub(crate) fn pipeline_cache(&self) -> vk::PipelineCache {
        let existing = self.pipeline_cache.get();
        if existing != vk::PipelineCache::null() {
            return existing;
        }
        // SAFETY: category 2 (ash dispatch): device live; the default
        // info (no initial data) is a local; the callbacks' ledger
        // outlives the cache, which the spine destroys at teardown.
        let created = unsafe {
            self.device.create_pipeline_cache(
                &vk::PipelineCacheCreateInfo::default(),
                Some(&self.alloc_cbs()),
            )
        }
        .unwrap_or_default();
        self.pipeline_cache.set(created);
        created
    }
}

impl Device {
    /// Everything the driver has compiled for the general pipelines
    /// created on this device so far, as bytes to keep between runs
    /// (for [`load_pipeline_cache`](Self::load_pipeline_cache)). Empty
    /// when the driver has nothing to give.
    #[must_use]
    pub fn pipeline_cache_data(&self) -> Vec<u8> {
        let cache = self.shared.pipeline_cache();
        if cache == vk::PipelineCache::null() {
            return Vec::new();
        }
        // SAFETY: category 2 (ash dispatch): device and cache live; the
        // crate is single-threaded, so nothing else uses the cache
        // during the call.
        let payload =
            unsafe { self.shared.device.get_pipeline_cache_data(cache) }.unwrap_or_default();
        if payload.is_empty() {
            Vec::new()
        } else {
            wrap(&payload)
        }
    }

    /// Seed the pipeline cache with bytes saved by an earlier run, so
    /// pipelines created afterwards reuse what was compiled then. Call
    /// it before creating pipelines.
    ///
    /// Returns whether the data was taken. The bytes are untrusted: data
    /// that is truncated, damaged anywhere (its length and a hash of the
    /// whole payload are checked), written by a different adapter or
    /// driver build, or not a pipeline cache at all is refused here,
    /// before the driver sees it, and changes nothing.
    #[allow(
        clippy::must_use_candidate,
        reason = "seeding is best effort: ignoring the answer is a legitimate use"
    )]
    pub fn load_pipeline_cache(&self, data: &[u8]) -> bool {
        let shared = &self.shared;
        let Some(data) = unwrap(data) else {
            return false;
        };
        if shared.lost.poisoned()
            || !header_matches(
                data,
                shared.adapter.vendor_id,
                shared.adapter.device_id,
                &shared.caps.pipeline_cache_uuid,
            )
        {
            return false;
        }
        let target = shared.pipeline_cache();
        if target == vk::PipelineCache::null() {
            return false;
        }
        let info = vk::PipelineCacheCreateInfo::default().initial_data(data);
        // SAFETY: category 2 (ash dispatch): device live; the info
        // borrows `data` for the call; the seeded cache is merged into
        // the device's own and destroyed before returning, with the
        // callbacks it was created with.
        unsafe {
            let Ok(seeded) = shared
                .device
                .create_pipeline_cache(&info, Some(&shared.alloc_cbs()))
            else {
                return false;
            };
            let merged = shared.device.merge_pipeline_caches(target, &[seeded]);
            shared
                .device
                .destroy_pipeline_cache(seeded, Some(&shared.alloc_cbs()));
            merged.is_ok()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{HEADER_BYTES, header_matches, unwrap, wrap};

    #[test]
    fn a_damaged_or_truncated_envelope_is_refused() {
        let payload: Vec<u8> = (0..200u8).collect();
        let whole = wrap(&payload);
        assert_eq!(unwrap(&whole), Some(payload.as_slice()));
        // Every single-bit flip anywhere — envelope or payload — and
        // every truncation is told apart from the whole file.
        for at in 0..whole.len() {
            let mut damaged = whole.clone();
            damaged[at] ^= 0x10;
            assert_eq!(unwrap(&damaged), None, "bit flip at byte {at}");
            assert_eq!(unwrap(&whole[..at]), None, "cut at byte {at}");
        }
        let mut longer = whole.clone();
        longer.push(0);
        assert_eq!(unwrap(&longer), None, "trailing bytes");
        assert_eq!(unwrap(&[]), None);
    }

    fn header(len: u32, version: u32, vendor: u32, device: u32, uuid: [u8; 16]) -> Vec<u8> {
        let mut bytes = Vec::new();
        for word in [len, version, vendor, device] {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
        bytes.extend_from_slice(&uuid);
        bytes
    }

    #[test]
    fn only_this_adapters_header_is_accepted() {
        let uuid = [7u8; 16];
        let good = header(32, 1, 0x10DE, 0x2F04, uuid);
        assert_eq!(good.len(), HEADER_BYTES);
        assert!(header_matches(&good, 0x10DE, 0x2F04, &uuid));
        let mut with_payload = good.clone();
        with_payload.extend_from_slice(&[1, 2, 3]);
        assert!(header_matches(&with_payload, 0x10DE, 0x2F04, &uuid));

        assert!(!header_matches(&[], 0x10DE, 0x2F04, &uuid), "empty");
        assert!(
            !header_matches(&good[..31], 0x10DE, 0x2F04, &uuid),
            "truncated"
        );
        assert!(
            !header_matches(&good, 0x1002, 0x2F04, &uuid),
            "another vendor"
        );
        assert!(
            !header_matches(&good, 0x10DE, 0x0001, &uuid),
            "another device"
        );
        assert!(
            !header_matches(&good, 0x10DE, 0x2F04, &[8u8; 16]),
            "another driver build"
        );
        let wrong_version = header(32, 2, 0x10DE, 0x2F04, uuid);
        assert!(
            !header_matches(&wrong_version, 0x10DE, 0x2F04, &uuid),
            "another version"
        );
        let wrong_length = header(64, 1, 0x10DE, 0x2F04, uuid);
        assert!(
            !header_matches(&wrong_length, 0x10DE, 0x2F04, &uuid),
            "another header length"
        );
    }

    /// A whole cache header naming this adapter and its driver build, in
    /// an undamaged envelope, passes every check, reaches the driver and
    /// is merged into the device's cache, which still answers afterwards;
    /// the same header naming another driver build is refused. Built
    /// here rather than saved from the driver, because some drivers hand
    /// back less than a whole header of their own.
    #[test]
    fn a_whole_header_for_this_adapter_is_merged_into_the_device_cache() {
        use crate::{Device, DeviceDesc, Validation};
        let desc = DeviceDesc {
            app_name: "renew-rhi-pipeline-cache-unit",
            validation: Validation::IfAvailable,
        };
        let Ok(gpu) = Device::new(&desc) else { return };
        let (adapter, mut uuid) = (gpu.adapter(), gpu.shared.caps.pipeline_cache_uuid);
        let length = u32::try_from(HEADER_BYTES).expect("a small header");
        let ours = header(length, 1, adapter.vendor_id, adapter.device_id, uuid);
        assert!(
            gpu.load_pipeline_cache(&wrap(&ours)),
            "this adapter's header"
        );
        uuid[0] ^= 0xFF;
        let theirs = header(length, 1, adapter.vendor_id, adapter.device_id, uuid);
        assert!(!gpu.load_pipeline_cache(&wrap(&theirs)), "another build");
        let saved = gpu.pipeline_cache_data();
        assert!(
            unwrap(&saved).is_some_and(|payload| !payload.is_empty()),
            "the merged cache still hands back its bytes"
        );
        let report = gpu.validation_report();
        assert_eq!(report.errors, 0, "{:?}", report.first_messages);
    }
}
