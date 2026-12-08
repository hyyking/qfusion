//! Content lookup and decoded-sound caching.
//!
//! The background audio worker owns [`crate::cache::SoundCache`]. It normalizes
//! names, tries legacy WAV/OGG candidate names, and memoizes decoded buffers and
//! load failures. Callers use [`crate::system::AudioSystem`] requests rather than
//! accessing this synchronous worker-internal cache.
//!
//! [`crate::cache::SoundSource::read`] is deliberately small: implementations
//! return complete encoded assets from a virtual filesystem, asset manager, or
//! in-memory test source. The worker performs these reads; stream decoding then
//! feeds bounded PCM chunks to the mixer. [`crate::cache::candidate_paths`] only
//! constructs candidate names and does not probe the source.
//!
//! # Failure contracts
//!
//! A missing asset produces [`crate::cache::SoundError::NotFound`] with every path that was tried.
//! If a path exists but its WAV or Ogg data is malformed or unsupported,
//! [`crate::cache::SoundError::Decode`] is returned immediately. The cache does not try a later
//! container after a decode failure, since a readable but bad file is a content
//! problem rather than a missing-file result.

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use qf_content::assets::{AssetManager, paths};
use qf_content::vfs::Vfs;

use crate::decode::{self, DecodeError};
use crate::mixer::Buffer;

/// Where sound files come from.
///
/// The asynchronous audio worker owns the source for its lifetime, so
/// implementations must be movable to that worker thread.
pub trait SoundSource: Send + 'static {
    /// Returns the bytes stored at `path`, or `None` if the path is unavailable.
    ///
    /// Implementations should not perform caching or decoding. Return `None` for
    /// both an absent path and source-level read failure; [`SoundError`] records
    /// the lookup paths tried by the cache rather than implementation-specific I/O
    /// details.
    fn read(&self, path: &str) -> Option<Vec<u8>>;
}

impl SoundSource for Vfs {
    fn read(&self, path: &str) -> Option<Vec<u8>> {
        Vfs::read(self, path).ok()
    }
}

impl SoundSource for Arc<AssetManager> {
    fn read(&self, path: &str) -> Option<Vec<u8>> {
        AssetManager::read(self, path).ok()
    }
}

/// Error encountered while locating or decoding a named sound asset.
///
/// [`Self::NotFound`] means none of the candidate paths returned bytes.
/// [`Self::Decode`] means the first readable candidate could not be decoded,
/// and the cache stops lookup for that request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SoundError {
    /// No candidate path returned bytes from the source.
    NotFound {
        /// The requested sound name.
        name: String,
        /// Candidate asset paths attempted from that name.
        tried: Vec<String>,
    },
    /// A candidate path was readable, but its contents could not be decoded.
    Decode {
        /// Candidate path whose bytes failed decoding.
        path: String,
        /// Container-specific decoding failure.
        error: DecodeError,
    },
}

impl fmt::Display for SoundError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound { name, tried } => {
                write!(f, "sound {name} not found (tried {})", tried.join(", "))
            }
            Self::Decode { path, error } => write!(f, "cannot decode {path}: {error}"),
        }
    }
}

impl std::error::Error for SoundError {}

/// Candidate files for a legacy sound name: an explicit extension is tried first and then
/// the other supported container (maps reference `.wav` names that ship as `.ogg`); a name
/// without extension tries `.ogg` before `.wav`.
///
/// The function only normalizes and constructs paths. It does not access a filesystem
/// or check whether a candidate exists.
///
/// # Device-free example
///
/// ```
/// use qf_audio::cache::candidate_paths;
///
/// assert_eq!(
///     candidate_paths("Sounds/B"),
///     ["sounds/b.ogg", "sounds/b.wav"],
/// );
/// assert_eq!(
///     candidate_paths("sounds/a.wav"),
///     ["sounds/a.wav", "sounds/a.ogg"],
/// );
/// ```
pub fn candidate_paths(name: &str) -> Vec<String> {
    paths::sound_candidates(name)
}

/// Worker-private cache of decoded sounds for a [`SoundSource`].
///
/// Keys are normalized with trim and ASCII lowercase operations before lookup.
/// `len` counts only successful loaded buffers; a `NotFound` or `Decode` entry is
/// retained as a memoized failure but does not increase the length.
///
/// The cache is neither a renderer nor a mixer. It is owned and accessed only by
/// the background audio worker, so it has no internal synchronization.
pub(crate) struct SoundCache<S> {
    source: S,
    loaded: HashMap<String, Result<Arc<Buffer>, SoundError>>,
}

impl<S: SoundSource> SoundCache<S> {
    /// Creates an empty cache that reads through `source`.
    ///
    /// This method does not read or decode anything. Entries are populated lazily
    /// on the first successful or failing call to [`Self::get`].
    pub(crate) fn new(source: S) -> Self {
        Self {
            source,
            loaded: HashMap::new(),
        }
    }

    /// Returns the source used for asset reads.
    pub(crate) fn source(&self) -> &S {
        &self.source
    }

    /// Loads, decodes, and caches `name`.
    ///
    /// The lookup key is the trimmed, ASCII-lowercased name. An explicit extension
    /// is tried first, followed by the alternate supported container for that
    /// basename. Names without an extension try `.ogg` before `.wav`.
    ///
    /// Successful and failed loads are both memoized. Repeated successful calls
    /// return cloned `Arc`s for the same buffer; repeated failures return cloned
    /// [`SoundError`] values. The cache therefore retains one successful buffer
    /// independently of any mixer voice.
    ///
    /// # Errors
    ///
    /// Returns [`SoundError::NotFound`] if none of the candidate paths are readable,
    /// or [`SoundError::Decode`] if the first readable candidate cannot be decoded.
    /// Decode errors stop lookup; a later candidate is not tried as a substitute.
    ///
    pub(crate) fn get(&mut self, name: &str) -> Result<Arc<Buffer>, SoundError> {
        profiling::scope!("qf_audio::cache_get");
        let key = name.trim().to_ascii_lowercase();
        if let Some(entry) = self.loaded.get(&key) {
            return entry.clone();
        }
        let result = self.load(name);
        self.loaded.insert(key, result.clone());
        result
    }

    fn load(&self, name: &str) -> Result<Arc<Buffer>, SoundError> {
        let tried = candidate_paths(name);
        for path in &tried {
            let Some(data) = self.source.read(path) else {
                continue;
            };
            let pcm = decode::decode(&data).map_err(|error| SoundError::Decode {
                path: path.clone(),
                error,
            })?;
            return Ok(Arc::new(Buffer {
                name: path.clone(),
                sample_rate: pcm.sample_rate,
                channels: pcm.channels,
                samples: pcm.samples.into(),
            }));
        }
        Err(SoundError::NotFound {
            name: name.to_string(),
            tried,
        })
    }

    /// Returns the number of successfully decoded buffers retained by this cache.
    ///
    /// Memoized missing or corrupt entries are not counted.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.loaded.values().filter(|r| r.is_ok()).count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::tests::make_wav;
    use std::cell::Cell;
    use std::collections::HashMap;

    #[derive(Default)]
    pub(crate) struct MemorySource {
        pub files: HashMap<String, Vec<u8>>,
        pub reads: Cell<usize>,
    }

    impl SoundSource for MemorySource {
        fn read(&self, path: &str) -> Option<Vec<u8>> {
            self.reads.set(self.reads.get() + 1);
            self.files.get(path).cloned()
        }
    }

    #[test]
    fn candidates_cover_both_containers() {
        assert_eq!(
            candidate_paths("sounds/a/b.wav"),
            ["sounds/a/b.wav", "sounds/a/b.ogg"]
        );
        assert_eq!(
            candidate_paths("Sounds/B"),
            ["sounds/b.ogg", "sounds/b.wav"]
        );
        assert_eq!(candidate_paths("/x.OGG"), ["x.ogg", "x.wav"]);
    }

    #[test]
    fn caches_loaded_sounds() {
        let mut src = MemorySource::default();
        src.files
            .insert("sounds/a.wav".into(), make_wav(8000, 1, &[1, 2, 3]));
        let mut cache = SoundCache::new(src);
        let a = cache.get("sounds/a").unwrap();
        let b = cache.get("SOUNDS/A").unwrap();
        assert!(Arc::ptr_eq(&a, &b));
        assert_eq!(cache.source().reads.get(), 2, "ogg miss then wav hit, once");
        assert_eq!(
            (a.name.as_str(), a.frames(), cache.len()),
            ("sounds/a.wav", 3, 1)
        );
    }

    #[test]
    fn missing_sound_is_an_error_every_time() {
        let mut cache = SoundCache::new(MemorySource::default());
        for _ in 0..2 {
            let err = cache.get("sounds/none").unwrap_err();
            assert!(matches!(err, SoundError::NotFound { .. }));
            assert!(err.to_string().contains("sounds/none.ogg"));
        }
    }

    #[test]
    fn corrupt_file_is_a_decode_error_not_a_fallback() {
        let mut src = MemorySource::default();
        src.files
            .insert("sounds/bad.ogg".into(), b"garbage!".to_vec());
        src.files
            .insert("sounds/bad.wav".into(), make_wav(8000, 1, &[1]));
        let mut cache = SoundCache::new(src);
        assert!(matches!(
            cache.get("sounds/bad.ogg"),
            Err(SoundError::Decode { .. })
        ));
    }
}
