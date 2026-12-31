//! Audio duration from stored bytes: a very short voice note is treated as
//! "heard nothing", so a pocket tap or a cut-off recording is never answered as speech.
//!
//! Duration comes from Discord's attachment metadata when present; the original audio
//! file bytes are parsed only as a fallback. No word lists, no model: only numbers.

use letopis_core::capture::{Capture, CaptureKind};

use super::ProcessCapture;

/// A voice note shorter than this is a pocket tap or cut-off recording, not speech
/// (r1: a 0.27 s note). A real one-word answer in a 2 s note is speech, so the
/// threshold stays low and the transcript is trusted otherwise.
const SILENCE_MAX_SECS: f64 = 1.0;

/// Whether this voice capture is silence/noise, not speech: a very short note,
/// or an empty transcript. `audio_secs` is the known duration when available; `None`
/// means unknown, so only the empty-transcript rule applies. A failed transcription (no
/// transcript) is never silence.
pub(super) fn silence_not_speech(capture: &Capture, audio_secs: Option<f64>) -> bool {
    if capture.input.kind != CaptureKind::Voice {
        return false;
    }
    // A failed transcription (no transcript at all) is handled as a retry/failure,
    // not as "heard nothing".
    let Some(transcript) = capture.enrichment.transcript.as_deref() else {
        return false;
    };
    // Typed text riding along means the user said something on purpose.
    if !capture.input.raw_text.trim().is_empty() {
        return false;
    }
    if let Some(secs) = audio_secs
        && secs < SILENCE_MAX_SECS
    {
        return true;
    }
    transcript.trim().is_empty()
}

impl ProcessCapture {
    /// The known audio duration in seconds. Prefers Discord's attachment
    /// duration when present; falls back to parsing the stored audio bytes. `None` when
    /// unknown — the silence check then falls back to the empty-transcript rule only.
    pub(super) async fn audio_duration_secs(&self, capture: &Capture) -> Option<f64> {
        let audio = capture.input.files.iter().find(|f| f.is_audio())?;
        if let Some(secs) = audio.duration_secs {
            return Some(secs);
        }
        let bytes = match self.deps.files.get(&audio.sha256).await {
            Ok(bytes) => bytes,
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    capture = %capture.id,
                    "could not read the audio file for duration"
                );
                return None;
            }
        };
        duration_secs(&bytes, &audio.mime)
    }
}

/// Duration of the audio in `bytes`, when the format is one we can read. `None` when the
/// format is unknown or the bytes are not a valid container — in that case the caller
/// must not treat the note as silence.
pub(super) fn duration_secs(bytes: &[u8], mime: &str) -> Option<f64> {
    let mime = mime.trim().to_ascii_lowercase();
    if mime == "audio/wav"
        || mime == "audio/wave"
        || mime == "audio/x-wav"
        || bytes.starts_with(b"RIFF")
    {
        return wav_duration_secs(bytes);
    }
    if mime == "audio/ogg" || mime == "audio/opus" || bytes.starts_with(b"OggS") {
        return ogg_duration_secs(bytes);
    }
    None
}

/// Duration of a PCM WAV from its header. Supports the common 16-bit PCM form; returns
/// `None` when the header is missing or inconsistent.
fn wav_duration_secs(bytes: &[u8]) -> Option<f64> {
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    // Walk chunks to find "fmt " and "data".
    let mut pos = 12usize;
    let mut byte_rate: Option<u32> = None;
    let mut data_bytes: Option<u64> = None;
    let mut data_offset: Option<usize> = None;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().ok()?) as usize;
        let body = pos + 8;
        if id == b"fmt " && size >= 16 && body + 16 <= bytes.len() {
            // Use the header's byte-rate field (bytes 8..12 of fmt body).
            let rate = u32::from_le_bytes(bytes[body + 8..body + 12].try_into().ok()?);
            if rate > 0 {
                byte_rate = Some(rate);
            }
        } else if id == b"data" {
            let declared = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().ok()?);
            data_offset = Some(body);
            // 0 or 0xFFFFFFFF means "to end of file".
            if declared == 0 || declared == u32::MAX {
                data_bytes = None;
            } else {
                data_bytes = Some(u64::from(declared));
            }
            break;
        }
        // Chunks are word-aligned.
        let advance = 8usize.saturating_add(size).saturating_add(size % 2);
        if advance == 0 {
            break;
        }
        let next = pos.saturating_add(advance);
        if next <= pos || next > bytes.len() {
            break;
        }
        pos = next;
    }
    let rate = f64::from(byte_rate?);
    let body = data_offset?;
    let available = bytes.len().saturating_sub(body) as u64;
    let data = match data_bytes {
        Some(size) => size.min(available),
        None => available,
    };
    if rate <= 0.0 {
        return None;
    }
    Some((data as f64) / rate)
}

/// Duration of an Ogg stream from its page headers: the last page's granule position
/// over the sample rate from the OpusHead/Vorbis identification header. Returns `None`
/// when the stream is not a readable Ogg Opus/Vorbis file.
fn ogg_duration_secs(bytes: &[u8]) -> Option<f64> {
    let mut pos = 0usize;
    let mut sample_rate: Option<u64> = None;
    let mut pre_skip: u64 = 0;
    let mut last_granule: Option<u64> = None;
    while pos + 27 <= bytes.len() {
        if &bytes[pos..pos + 4] != b"OggS" {
            // Try to resync to the next page marker.
            let Some(next) = bytes[pos + 1..].windows(4).position(|w| w == b"OggS") else {
                break;
            };
            pos = pos + 1 + next;
            continue;
        }
        let segments = bytes[pos + 26] as usize;
        let table_end = pos + 27 + segments;
        if table_end > bytes.len() {
            break;
        }
        let body_len: usize = bytes[pos + 27..table_end].iter().map(|&b| b as usize).sum();
        let body_start = table_end;
        let body_end = body_start.saturating_add(body_len);
        if body_end > bytes.len() {
            break;
        }
        let granule = u64::from_le_bytes(bytes[pos + 6..pos + 14].try_into().ok()?);
        if granule != u64::MAX {
            last_granule = Some(granule);
        }
        if sample_rate.is_none() {
            let body = &bytes[body_start..body_end];
            if let Some((rate, skip)) = opus_head(body) {
                sample_rate = Some(rate);
                pre_skip = skip;
            } else {
                sample_rate = vorbis_sample_rate(body);
            }
        }
        if body_end == pos {
            break;
        }
        pos = body_end;
    }
    let rate = sample_rate?;
    let granule = last_granule?;
    if rate == 0 {
        return None;
    }
    let playable = granule.saturating_sub(pre_skip);
    Some(playable as f64 / rate as f64)
}

/// The Opus sample rate and pre-skip when `body` is an OpusHead packet.
fn opus_head(body: &[u8]) -> Option<(u64, u64)> {
    // OpusHead: "OpusHead" (8) + version (1) + channels (1) + pre_skip (2 LE) + input_rate (4)
    if body.len() >= 16 && &body[0..8] == b"OpusHead" {
        let skip = u16::from_le_bytes(body[10..12].try_into().ok()?);
        // Granule positions are in 48 kHz units regardless of the original input rate.
        return Some((48_000, u64::from(skip)));
    }
    None
}

/// The Vorbis sample rate when `body` is a Vorbis identification header.
fn vorbis_sample_rate(body: &[u8]) -> Option<u64> {
    // "\x01vorbis" (7) + version (4) + channels (1) + sample_rate (4)
    if body.len() >= 16 && body[0] == 0x01 && &body[1..7] == b"vorbis" {
        let rate = u32::from_le_bytes(body[12..16].try_into().ok()?);
        if rate > 0 {
            return Some(u64::from(rate));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav(seconds: f64) -> Vec<u8> {
        let sample_rate: u32 = 16_000;
        let channels: u16 = 1;
        let bits: u16 = 16;
        let samples = (sample_rate as f64 * seconds) as u32;
        let data_len = samples * u32::from(channels) * u32::from(bits / 8);
        let byte_rate = sample_rate * u32::from(channels) * u32::from(bits / 8);
        let block_align = channels * (bits / 8);
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data_len).to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&16u32.to_le_bytes()); // pcm fmt chunk
        out.extend_from_slice(&1u16.to_le_bytes()); // pcm
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&sample_rate.to_le_bytes());
        out.extend_from_slice(&byte_rate.to_le_bytes());
        out.extend_from_slice(&block_align.to_le_bytes());
        out.extend_from_slice(&bits.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_len.to_le_bytes());
        out.resize(out.len() + data_len as usize, 0);
        out
    }

    #[test]
    fn wav_duration_is_read() {
        let bytes = wav(0.3);
        let d = duration_secs(&bytes, "audio/wav").unwrap();
        assert!((d - 0.3).abs() < 0.01, "got {d}");
    }

    #[test]
    fn wav_zero_data_size_uses_end_of_file() {
        let mut bytes = wav(2.0);
        // Set data chunk size to 0 (means "to end of file").
        // data chunk header starts at 36: "data" + size(4)
        bytes[40..44].copy_from_slice(&0u32.to_le_bytes());
        let d = duration_secs(&bytes, "audio/wav").unwrap();
        assert!((d - 2.0).abs() < 0.02, "got {d}");
    }

    #[test]
    fn wav_clamps_data_size_to_available_bytes() {
        let mut bytes = wav(1.0);
        // Claim way more data than is present.
        bytes[40..44].copy_from_slice(&999_999u32.to_le_bytes());
        let d = duration_secs(&bytes, "audio/wav").unwrap();
        assert!((d - 1.0).abs() < 0.02, "got {d}");
    }

    #[test]
    fn unknown_bytes_give_none() {
        assert!(duration_secs(&[1, 2, 3], "audio/ogg").is_none());
        assert!(duration_secs(&[], "audio/wav").is_none());
    }

    #[test]
    fn truncated_ogg_gives_none() {
        // A valid-looking start but cut off.
        let bytes = b"OggS\x00\x02";
        assert!(duration_secs(bytes, "audio/ogg").is_none());
    }

    #[test]
    fn opus_fixture_durations_are_read() {
        let short = include_bytes!("../../tests/fixtures/short_0_3.opus");
        let d = duration_secs(short, "audio/ogg").unwrap();
        assert!((d - 0.3).abs() < 0.15, "short got {d}");
        let long = include_bytes!("../../tests/fixtures/short_2_0.opus");
        let d = duration_secs(long, "audio/ogg").unwrap();
        assert!((d - 2.0).abs() < 0.15, "long got {d}");
    }

    #[test]
    fn truncated_opus_fixture_gives_none() {
        let short = include_bytes!("../../tests/fixtures/short_0_3.opus");
        let truncated = &short[..20.min(short.len())];
        assert!(duration_secs(truncated, "audio/ogg").is_none());
    }
}
