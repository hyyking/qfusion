//! Whole-buffer and incremental decoding for WAV and Ogg Vorbis sound data.
//!
//! [`crate::decode::decode`] examines the leading magic bytes and dispatches to [`crate::decode::decode_wav`] or
//! [`crate::decode::decode_ogg`]. Both decoders produce interleaved mono or stereo `f32` samples
//! with the source sample rate attached. [`StreamingDecoder`] exposes the same
//! formats as bounded chunks for background stream playback. Decoded values are
//! normalized where the source format is integer-based: 8-bit WAV is unsigned and centered about 128,
//! 16-, 24-, and 32-bit PCM are signed and scaled to approximately `[-1, 1]`, and
//! Ogg Vorbis samples are converted from i16 amplitude.
//!
//! This module performs no file or device I/O. It accepts a byte slice and returns
//! one owned [`crate::decode::Pcm`] value or a [`crate::decode::DecodeError`]. A source with no matching magic
//! bytes is never guessed from the filename.

use std::fmt;
use std::io::Cursor;
use std::io::{Read, Seek};
use std::sync::Arc;

/// Owned decoded PCM representation.
///
/// `sample_rate` is the source playback rate, `channels` is 1 for mono or 2 for
/// stereo, and `samples` is interleaved in source-channel order. This value is
/// produced by [`crate::decode::decode`], [`crate::decode::decode_wav`], or
/// [`crate::decode::decode_ogg`] and can be converted into a mixer
/// [`crate::mixer::Buffer`].
///
/// # Device-free example
///
/// ```
/// use qf_audio::decode::Pcm;
///
/// let pcm = Pcm {
///     sample_rate: 48_000,
///     channels: 2,
///     samples: vec![0.0, 1.0, 0.5, -0.5],
/// };
/// assert_eq!(pcm.frames(), 2);
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct Pcm {
    /// Playback sample rate in samples per second.
    pub sample_rate: u32,
    /// Interleaved channel count: 1 for mono or 2 for stereo.
    pub channels: u16,
    /// Owned interleaved PCM samples, in source-channel order.
    pub samples: Vec<f32>,
}

impl Pcm {
    /// Returns the number of complete frames in [`Self::samples`].
    ///
    /// A frame contains `channels` interleaved samples. The divisor is clamped
    /// to at least one; this does not validate the channel count for playback.
    pub fn frames(&self) -> usize {
        self.samples.len() / usize::from(self.channels.max(1))
    }
}

/// A container or format problem found while decoding sound bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeError {
    /// The bytes do not begin with a recognized RIFF/WAVE or OggS signature.
    UnknownFormat,
    /// A required chunk or header is absent or shorter than required; the payload
    /// names the missing information, such as `"fmt chunk"` or `"data chunk"`.
    Truncated(&'static str),
    /// The file is recognized but uses a channel or sample format this crate
    /// cannot decode; the payload describes the unsupported value.
    Unsupported(String),
    /// The file is structurally corrupted or an Ogg decoder reports invalid data;
    /// the payload contains decoder or validation detail.
    Corrupt(String),
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownFormat => write!(f, "not a RIFF/WAVE or Ogg file"),
            Self::Truncated(what) => write!(f, "truncated {what}"),
            Self::Unsupported(what) => write!(f, "unsupported {what}"),
            Self::Corrupt(what) => write!(f, "corrupt data: {what}"),
        }
    }
}

impl std::error::Error for DecodeError {}

/// Detects a supported container and decodes `data`.
///
/// RIFF data beginning with `RIFF` is passed to [`decode_wav`]; data beginning with
/// `OggS` is passed to [`decode_ogg`]. No attempt is made to inspect or infer the
/// container from extension or other metadata.
///
/// # Errors
///
/// Returns [`DecodeError::UnknownFormat`] when neither magic signature is present.
/// Recognized containers return the WAV- or Ogg-specific truncation, format, or
/// corruption errors documented on [`DecodeError`].
///
/// # Device-free example
///
/// ```
/// use qf_audio::decode::{decode, DecodeError};
///
/// let error = decode(b"plain text").unwrap_err();
/// assert_eq!(error, DecodeError::UnknownFormat);
/// ```
pub fn decode(data: &[u8]) -> Result<Pcm, DecodeError> {
    profiling::scope!("qf_audio::decode");
    if data.starts_with(b"RIFF") {
        decode_wav(data)
    } else if data.starts_with(b"OggS") {
        decode_ogg(data)
    } else {
        Err(DecodeError::UnknownFormat)
    }
}

/// Source format metadata for an incremental decoder.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StreamFormat {
    /// Source playback rate in samples per second.
    pub sample_rate: u32,
    /// Interleaved source channel count (one or two).
    pub channels: u16,
}

/// Incrementally decodes a WAV or Ogg Vorbis asset.
///
/// The encoded bytes are owned for the decoder's lifetime. Each call to
/// [`Self::read_chunk`] returns at most the requested number of complete source
/// frames as interleaved `f32` samples. `None` means end of stream.
pub struct StreamingDecoder {
    data: Arc<[u8]>,
    decoder: StreamingCodec,
}

enum StreamingCodec {
    Wav(WavChunkDecoder<Arc<[u8]>>),
    Ogg(OggChunkDecoder<Cursor<Arc<[u8]>>>),
}

impl StreamingDecoder {
    /// Creates an incremental decoder from a complete encoded asset.
    pub fn new(data: Vec<u8>) -> Result<Self, DecodeError> {
        let data: Arc<[u8]> = data.into();
        let decoder = Self::codec(Arc::clone(&data))?;
        Ok(Self { data, decoder })
    }

    fn codec(data: Arc<[u8]>) -> Result<StreamingCodec, DecodeError> {
        if data.starts_with(b"RIFF") {
            Ok(StreamingCodec::Wav(WavChunkDecoder::new(data)?))
        } else if data.starts_with(b"OggS") {
            Ok(StreamingCodec::Ogg(OggChunkDecoder::new(Cursor::new(
                data,
            ))?))
        } else {
            Err(DecodeError::UnknownFormat)
        }
    }

    /// Returns source sample rate and channel count.
    pub fn format(&self) -> StreamFormat {
        match &self.decoder {
            StreamingCodec::Wav(decoder) => decoder.format(),
            StreamingCodec::Ogg(decoder) => decoder.format(),
        }
    }

    /// Decodes up to `max_frames` source frames, returning `None` at end of stream.
    ///
    /// A zero frame request is treated as one frame so callers cannot accidentally
    /// create a non-advancing read loop.
    pub fn read_chunk(&mut self, max_frames: usize) -> Result<Option<Vec<f32>>, DecodeError> {
        match &mut self.decoder {
            StreamingCodec::Wav(decoder) => decoder.read_chunk(max_frames),
            StreamingCodec::Ogg(decoder) => decoder.read_chunk(max_frames),
        }
    }

    /// Restarts decoding from the beginning of the same encoded asset.
    pub fn rewind(&mut self) -> Result<(), DecodeError> {
        self.decoder = Self::codec(Arc::clone(&self.data))?;
        Ok(())
    }
}

fn u16_at(d: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([d[o], d[o + 1]])
}

fn u32_at(d: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([d[o], d[o + 1], d[o + 2], d[o + 3]])
}

const FORMAT_PCM: u16 = 1;
const FORMAT_FLOAT: u16 = 3;
const FORMAT_EXTENSIBLE: u16 = 0xFFFE;

#[derive(Clone, Copy)]
struct WavFormat {
    tag: u16,
    channels: u16,
    sample_rate: u32,
    bits: u16,
    data_start: usize,
    data_len: usize,
}

struct WavChunkDecoder<D> {
    data: D,
    format: WavFormat,
    offset: usize,
}

impl<D: AsRef<[u8]>> WavChunkDecoder<D> {
    fn new(data: D) -> Result<Self, DecodeError> {
        let format = parse_wav(data.as_ref())?;
        Ok(Self {
            data,
            format,
            offset: 0,
        })
    }

    fn format(&self) -> StreamFormat {
        StreamFormat {
            sample_rate: self.format.sample_rate,
            channels: self.format.channels,
        }
    }

    fn read_chunk(&mut self, max_frames: usize) -> Result<Option<Vec<f32>>, DecodeError> {
        let channels = usize::from(self.format.channels);
        let width = usize::from(self.format.bits / 8);
        let frame_bytes = width * channels;
        let remaining_frames = (self.format.data_len - self.offset) / frame_bytes;
        let frames = remaining_frames.min(max_frames.max(1));
        if frames == 0 {
            return Ok(None);
        }

        let start = self.format.data_start + self.offset;
        let end = start + frames * frame_bytes;
        let bytes = &self.data.as_ref()[start..end];
        let mut samples = Vec::with_capacity(frames * channels);
        for sample in bytes.chunks_exact(width) {
            samples.push(decode_wav_sample(
                self.format.tag,
                self.format.bits,
                sample,
            )?);
        }
        self.offset += frames * frame_bytes;
        Ok(Some(samples))
    }
}

fn parse_wav(data: &[u8]) -> Result<WavFormat, DecodeError> {
    if data.len() < 12 || &data[8..12] != b"WAVE" {
        return Err(DecodeError::UnknownFormat);
    }
    let mut format: Option<(u16, u16, u32, u16)> = None;
    let mut pcm: Option<(usize, usize)> = None;
    let mut offset = 12;
    while offset + 8 <= data.len() {
        let id = &data[offset..offset + 4];
        let size = u32_at(data, offset + 4) as usize;
        let body = offset + 8;
        let end = body.saturating_add(size).min(data.len());
        match id {
            b"fmt " => {
                if end - body < 16 {
                    return Err(DecodeError::Truncated("fmt chunk"));
                }
                let mut tag = u16_at(data, body);
                if tag == FORMAT_EXTENSIBLE {
                    if end - body < 26 {
                        return Err(DecodeError::Truncated("extensible fmt chunk"));
                    }
                    tag = u16_at(data, body + 24);
                }
                format = Some((
                    tag,
                    u16_at(data, body + 2),
                    u32_at(data, body + 4),
                    u16_at(data, body + 14),
                ));
            }
            b"data" => {
                pcm = Some((body, end - body));
                break;
            }
            _ => {}
        }
        offset = body.saturating_add(size).saturating_add(size & 1);
    }
    let (tag, channels, sample_rate, bits) = format.ok_or(DecodeError::Truncated("fmt chunk"))?;
    let (data_start, data_len) = pcm.ok_or(DecodeError::Truncated("data chunk"))?;
    if !(1..=2).contains(&channels) {
        return Err(DecodeError::Unsupported(format!("{channels} channels")));
    }
    if sample_rate == 0 {
        return Err(DecodeError::Corrupt("zero sample rate".into()));
    }
    if !matches!(
        (tag, bits),
        (FORMAT_PCM, 8 | 16 | 24 | 32) | (FORMAT_FLOAT, 32)
    ) {
        return Err(DecodeError::Unsupported(format!(
            "wav format tag {tag} with {bits} bits"
        )));
    }
    Ok(WavFormat {
        tag,
        channels,
        sample_rate,
        bits,
        data_start,
        data_len,
    })
}

fn decode_wav_sample(tag: u16, bits: u16, sample: &[u8]) -> Result<f32, DecodeError> {
    let value = match (tag, bits) {
        (FORMAT_PCM, 8) => (f32::from(sample[0]) - 128.0) / 128.0,
        (FORMAT_PCM, 16) => f32::from(i16::from_le_bytes([sample[0], sample[1]])) / 32768.0,
        (FORMAT_PCM, 24) => {
            (i32::from_le_bytes([0, sample[0], sample[1], sample[2]]) >> 8) as f32 / 8_388_608.0
        }
        (FORMAT_PCM, 32) => {
            i32::from_le_bytes([sample[0], sample[1], sample[2], sample[3]]) as f32
                / 2_147_483_648.0
        }
        (FORMAT_FLOAT, 32) => f32::from_le_bytes([sample[0], sample[1], sample[2], sample[3]]),
        _ => {
            return Err(DecodeError::Unsupported(format!(
                "wav format tag {tag} with {bits} bits"
            )));
        }
    };
    Ok(value)
}

struct OggChunkDecoder<R: Read + Seek> {
    reader: lewton::inside_ogg::OggStreamReader<R>,
    format: StreamFormat,
    pending: Vec<i16>,
    pending_offset: usize,
    finished: bool,
}

impl<R: Read + Seek> OggChunkDecoder<R> {
    fn new(source: R) -> Result<Self, DecodeError> {
        let reader = lewton::inside_ogg::OggStreamReader::new(source)
            .map_err(|error| DecodeError::Corrupt(error.to_string()))?;
        let channels = u16::from(reader.ident_hdr.audio_channels);
        if !(1..=2).contains(&channels) {
            return Err(DecodeError::Unsupported(format!("{channels} channels")));
        }
        let sample_rate = reader.ident_hdr.audio_sample_rate;
        if sample_rate == 0 {
            return Err(DecodeError::Corrupt("zero sample rate".into()));
        }
        Ok(Self {
            reader,
            format: StreamFormat {
                sample_rate,
                channels,
            },
            pending: Vec::new(),
            pending_offset: 0,
            finished: false,
        })
    }

    fn format(&self) -> StreamFormat {
        self.format
    }

    fn read_chunk(&mut self, max_frames: usize) -> Result<Option<Vec<f32>>, DecodeError> {
        let channels = usize::from(self.format.channels);
        let max_samples = max_frames.max(1).saturating_mul(channels);
        let mut samples = Vec::with_capacity(max_samples);
        while samples.len() < max_samples {
            if self.pending_offset < self.pending.len() {
                let available = self.pending.len() - self.pending_offset;
                let take = available.min(max_samples - samples.len());
                samples.extend(
                    self.pending[self.pending_offset..self.pending_offset + take]
                        .iter()
                        .map(|&sample| f32::from(sample) / 32768.0),
                );
                self.pending_offset += take;
                if self.pending_offset == self.pending.len() {
                    self.pending.clear();
                    self.pending_offset = 0;
                }
                continue;
            }
            if self.finished {
                break;
            }
            match self.reader.read_dec_packet_itl() {
                Ok(Some(packet)) => self.pending = packet,
                Ok(None) => self.finished = true,
                Err(error) => return Err(DecodeError::Corrupt(error.to_string())),
            }
        }
        if samples.is_empty() {
            Ok(None)
        } else {
            let complete_samples = samples.len() / channels * channels;
            samples.truncate(complete_samples);
            Ok((!samples.is_empty()).then_some(samples))
        }
    }
}

/// Decodes a RIFF/WAVE byte slice into interleaved mono or stereo `f32` PCM.
///
/// The implementation accepts PCM 8-, 16-, 24-, and 32-bit integer formats,
/// 32-bit floating-point PCM, and WAVE_FORMAT_EXTENSIBLE whose subformat tag is
/// one of those recognized formats. Only mono and stereo channel counts are
/// accepted. The returned sample count is truncated to complete channel frames
/// if the data chunk ends in a partial frame.
///
/// Chunk scanning recognizes `fmt ` and `data` and tolerates unknown chunks and
/// odd-byte padding. A declared data size larger than the available bytes is
/// clamped to the file length.
///
/// # Errors
///
/// Returns [`DecodeError::UnknownFormat`] for input that is not a complete
/// RIFF/WAVE header, [`DecodeError::Truncated`] for missing or short `fmt ` or
/// `data` chunks, [`DecodeError::Unsupported`] for unsupported channels or format
/// tags, and [`DecodeError::Corrupt`] for a zero sample rate.
pub fn decode_wav(data: &[u8]) -> Result<Pcm, DecodeError> {
    let mut decoder = WavChunkDecoder::new(data)?;
    let format = decoder.format();
    let mut samples = Vec::new();
    while let Some(chunk) = decoder.read_chunk(4096)? {
        samples.extend(chunk);
    }
    Ok(Pcm {
        sample_rate: format.sample_rate,
        channels: format.channels,
        samples,
    })
}

/// Decodes an Ogg Vorbis byte slice into interleaved mono or stereo `f32` PCM.
///
/// The decoder accepts the identification header and all packets reported by
/// `lewton::inside_ogg::OggStreamReader`. Vorbis integer samples are normalized
/// from the i16 amplitude range into `f32`; only one or two audio channels are
/// supported.
///
/// # Errors
///
/// Returns [`DecodeError::Unsupported`] for more than two channels and
/// [`DecodeError::Corrupt`] for invalid Ogg/Vorbis setup or packet decoding
/// failures. The original decoder message is retained in the variant payload.
pub fn decode_ogg(data: &[u8]) -> Result<Pcm, DecodeError> {
    let mut decoder = OggChunkDecoder::new(Cursor::new(data))?;
    let format = decoder.format();
    let mut samples = Vec::new();
    while let Some(chunk) = decoder.read_chunk(4096)? {
        samples.extend(chunk);
    }
    Ok(Pcm {
        sample_rate: format.sample_rate,
        channels: format.channels,
        samples,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Builds a canonical 16-bit PCM wav file.
    pub(crate) fn make_wav(rate: u32, channels: u16, samples: &[i16]) -> Vec<u8> {
        let data_len = (samples.len() * 2) as u32;
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data_len).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&(rate * u32::from(channels) * 2).to_le_bytes());
        out.extend_from_slice(&(channels * 2).to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_len.to_le_bytes());
        for s in samples {
            out.extend_from_slice(&s.to_le_bytes());
        }
        out
    }

    #[test]
    fn decodes_16_bit_mono() {
        let wav = make_wav(22_050, 1, &[0, 16384, -32768, 32767]);
        let pcm = decode(&wav).unwrap();
        assert_eq!(
            (pcm.sample_rate, pcm.channels, pcm.frames()),
            (22_050, 1, 4)
        );
        assert_eq!(pcm.samples[1], 0.5);
        assert_eq!(pcm.samples[2], -1.0);
    }

    #[test]
    fn streaming_wav_chunks_match_whole_decode_and_can_rewind() {
        let wav = make_wav(22_050, 2, &[0, 16384, -32768, 32767, 8192, -8192]);
        let expected = decode(&wav).unwrap();
        let mut decoder = StreamingDecoder::new(wav).unwrap();
        assert_eq!(
            decoder.format(),
            StreamFormat {
                sample_rate: expected.sample_rate,
                channels: expected.channels,
            }
        );

        let mut samples = Vec::new();
        while let Some(chunk) = decoder.read_chunk(2).unwrap() {
            assert!(chunk.len() <= 4);
            samples.extend(chunk);
        }
        assert_eq!(samples, expected.samples);

        decoder.rewind().unwrap();
        let first = decoder.read_chunk(1).unwrap().unwrap();
        assert_eq!(first, expected.samples[..2]);
    }

    #[test]
    fn skips_unknown_chunks_and_odd_padding() {
        let mut wav = make_wav(44_100, 2, &[100, -100, 200, -200]);
        let extra = [b"LIST".as_slice(), &3u32.to_le_bytes(), b"abc\0"].concat();
        wav.splice(36..36, extra);
        let pcm = decode(&wav).unwrap();
        assert_eq!((pcm.channels, pcm.frames()), (2, 2));
    }

    #[test]
    fn eight_bit_is_centered() {
        let mut wav = make_wav(8000, 1, &[0, 0]);
        wav[34] = 8;
        wav[40..44].copy_from_slice(&2u32.to_le_bytes());
        wav.truncate(46);
        wav[44] = 128;
        wav[45] = 255;
        let pcm = decode(&wav).unwrap();
        assert_eq!(pcm.samples[0], 0.0);
        assert!(pcm.samples[1] > 0.99);
    }

    #[test]
    fn rejects_garbage_and_truncated_input() {
        assert_eq!(decode(b"hello world!"), Err(DecodeError::UnknownFormat));
        assert!(decode(b"RIFF\0\0\0\0WAVE").is_err());
        let mut wav = make_wav(8000, 1, &[1, 2]);
        wav[20] = 2; // ADPCM
        assert!(matches!(decode(&wav), Err(DecodeError::Unsupported(_))));
        assert!(decode(b"OggSnot really vorbis").is_err());
    }

    #[test]
    fn rejects_more_than_two_channels() {
        let wav = make_wav(8000, 6, &[0; 12]);
        assert!(matches!(decode(&wav), Err(DecodeError::Unsupported(_))));
    }
}
