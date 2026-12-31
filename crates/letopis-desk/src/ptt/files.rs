//! The file work the recorder needs: the private directories, the recording's own
//! file, the outbox move, the pid file and the wav measurements.

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use super::{PttError, WAV_HEADER_BYTES, wav_seconds};

/// The recorder's sample rate, in Hz.
const RATE: u32 = 16_000;

/// Makes `dir` private: 0700 whether it is created here or already exists.
pub(super) fn ensure_dir(dir: &Path) -> Result<(), PttError> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
            Ok(())
        }
        Err(error) => Err(error.into()),
    }
}

/// The current Unix time in milliseconds, for the recording's file name. The desk
/// helper is an adapter on the desktop, outside the hub, so the `Clock` port (R14)
/// does not reach it (as in `letopis-collect`).
#[allow(
    clippy::disallowed_methods,
    reason = "the desk helper is an adapter (R14): it runs outside the hub, where the Clock port does not reach"
)]
pub(super) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| u64::try_from(since.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// Creates the recording's file empty, fresh and private (0600): `pw-record` keeps
/// the mode it finds.
pub(super) fn create_recording(path: &Path) -> Result<(), PttError> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true).mode(0o600);
    options.open(path)?;
    Ok(())
}

/// Moves every `rec-*.wav` left in the runtime directory to the outbox: no live
/// recorder writes them (the pid file said none lives). More than the 44 header bytes
/// and at least `min_seconds` long: kept — with the header's sizes fixed from the
/// file's length first, so a crash never sends the hub a file that claims to be
/// empty; a header-only file is never kept, also with `min_seconds = 0`. A leftover
/// that cannot be moved never prevents the new recording: it stays where it is, the
/// problem is named, and the next start tries again. `Ok((kept, problem))`.
pub(super) fn move_leftovers(
    dir: &Path,
    outbox: &Path,
    min_seconds: f64,
) -> Result<(bool, Option<String>), PttError> {
    // A crash mid-copy leaves half-written scratch behind: the next move starts
    // clean by removing stale .part files. Best effort — scratch is never a
    // recording, so a failed cleanup is not the user's problem.
    clean_scratch(outbox);
    let mut kept = false;
    let mut problem = None;
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        let is_recording = path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("rec-") && name.ends_with(".wav"));
        if !is_recording {
            continue;
        }
        let bytes = wav_len(&path)?.unwrap_or(0);
        if bytes > WAV_HEADER_BYTES && wav_seconds(bytes) >= min_seconds {
            // A hard kill can leave the sizes stale here too: fix them before the
            // move. A failure stays a named problem — the leftover is left alone.
            if let Err(error) = fix_header(&path, bytes) {
                note(&mut problem, &error);
                continue;
            }
            match move_to_outbox(&path, outbox) {
                Ok(_) => kept = true,
                Err(error) => note(&mut problem, &error),
            }
        } else if let Err(error) = remove_file(&path) {
            note(&mut problem, &error);
        }
    }
    Ok((kept, problem))
}

/// The first problem text wins: one sentence for the user, not a list.
fn note(problem: &mut Option<String>, error: &PttError) {
    if problem.is_none() {
        *problem = Some(error.to_string());
    }
}

/// Removes stale `*.part` scratch in the outbox (a crash mid-copy leaves one
/// behind). Best effort: the scratch is ours, never a recording.
fn clean_scratch(outbox: &Path) {
    let Ok(entries) = std::fs::read_dir(outbox) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) == Some("part") {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Moves a recording into the outbox under the same name. The two directories may be
/// on different file systems: copy to `<name>.part` (0600), sync it, rename, then
/// remove the source. Nothing in the outbox is ever overwritten — a name already
/// there fails the move — and when the move fails the source stays where the error
/// says it is.
pub(super) fn move_to_outbox(source: &Path, outbox: &Path) -> Result<PathBuf, PttError> {
    ensure_dir(outbox)?;
    match try_move_to_outbox(source, outbox) {
        Ok(path) => Ok(path),
        Err(source_error) => Err(PttError::MoveFailed {
            path: source.to_path_buf(),
            source: source_error,
        }),
    }
}

/// The move itself: the destination must not be overwritten — the same content means
/// the move already happened (a crash between the rename and the removal), and
/// different content takes a free name.
fn try_move_to_outbox(source: &Path, outbox: &Path) -> io::Result<PathBuf> {
    let Some(name) = source.file_name().and_then(|name| name.to_str()) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the recording has no file name",
        ));
    };
    let mut dest = outbox.join(name);
    if dest.exists() {
        if same_content(source, &dest)? {
            // The crash came between the rename and the removal: the recording is
            // already kept — drop the source and go on.
            std::fs::remove_file(source)?;
            return Ok(dest);
        }
        // Different content: take a free name; the outbox is never overwritten.
        dest = free_name(outbox, name)?;
    }
    let part_name = dest
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "the destination has no file name",
            )
        })?;
    let part = outbox.join(format!("{part_name}.part"));
    copy_into(source, &part)?;
    std::fs::rename(&part, &dest)?;
    // The rename is on disk before the source goes: sync the outbox directory.
    sync_dir(outbox)?;
    std::fs::remove_file(source)?;
    Ok(dest)
}

/// Syncs a directory so a rename inside it survives a crash.
fn sync_dir(dir: &Path) -> io::Result<()> {
    std::fs::File::open(dir)?.sync_all()
}

/// Whether two files hold the same bytes.
fn same_content(a: &Path, b: &Path) -> io::Result<bool> {
    Ok(std::fs::read(a)? == std::fs::read(b)?)
}

/// A free name in the outbox for `name`: `<stem>-2.wav`, `<stem>-3.wav`, … — a
/// leftover whose name is taken with different content never overwrites it.
fn free_name(outbox: &Path, name: &str) -> io::Result<PathBuf> {
    let stem = name.strip_suffix(".wav").unwrap_or(name);
    for suffix in 2..=999 {
        let candidate = outbox.join(format!("{stem}-{suffix}.wav"));
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "the outbox has no free name for the recording",
    ))
}

/// Copies `source` into `part`, fresh and private (0600), and syncs it.
fn copy_into(source: &Path, part: &Path) -> io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = std::fs::File::open(source)?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true).mode(0o600);
    let mut part_file = options.open(part)?;
    std::io::copy(&mut file, &mut part_file)?;
    part_file.sync_all()?;
    Ok(())
}

/// A hard kill can leave the wav header's sizes stale although the data is there:
/// before a recording is kept, set the RIFF size (bytes 4–7) and the data size
/// (bytes 40–43) from the file's length when they do not match — only when bytes
/// 0–3 are `RIFF` and 36–39 are `data`.
pub(super) fn fix_header(path: &Path, len: u64) -> Result<(), PttError> {
    use std::io::{Read, Seek, SeekFrom, Write};
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)?;
    let mut header = [0u8; WAV_HEADER_BYTES as usize];
    file.read_exact(&mut header)?;
    if &header[0..4] != b"RIFF" || &header[36..40] != b"data" {
        return Ok(());
    }
    let Ok(riff_now) = <[u8; 4]>::try_from(&header[4..8]) else {
        return Ok(());
    };
    let Ok(data_now) = <[u8; 4]>::try_from(&header[40..44]) else {
        return Ok(());
    };
    let riff_want = u32::try_from(len.saturating_sub(8)).unwrap_or(u32::MAX);
    let data_want = u32::try_from(len.saturating_sub(WAV_HEADER_BYTES)).unwrap_or(u32::MAX);
    if u32::from_le_bytes(riff_now) != riff_want {
        file.seek(SeekFrom::Start(4))?;
        file.write_all(&riff_want.to_le_bytes())?;
    }
    if u32::from_le_bytes(data_now) != data_want {
        file.seek(SeekFrom::Start(40))?;
        file.write_all(&data_want.to_le_bytes())?;
    }
    file.sync_all()?;
    Ok(())
}

/// The recorder's argv: the fixed rate, mono, s16, the sample cap and the wav path.
pub(super) fn record_args(max_seconds: f64, wav: &Path) -> Vec<String> {
    // The cap is bounded by the config (5–300 s), so the cast cannot overflow.
    let samples = (max_seconds * f64::from(RATE)) as u64;
    vec![
        "--rate".to_string(),
        RATE.to_string(),
        "--channels".to_string(),
        "1".to_string(),
        "--format".to_string(),
        "s16".to_string(),
        "--sample-count".to_string(),
        samples.to_string(),
        wav.to_string_lossy().into_owned(),
    ]
}

/// Reads the pid file — the pid, then the file name of its wav: `None` when it is
/// missing or holds garbage (garbage is removed — a file that cannot name a pid and a
/// wav is stale by definition).
pub(super) fn read_pid(path: &Path) -> Result<Option<(u32, String)>, PttError> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut lines = text.lines();
    let (Some(pid_line), Some(wav_line)) = (lines.next(), lines.next()) else {
        drop_garbage(path);
        return Ok(None);
    };
    match (pid_line.trim().parse::<u32>(), wav_line.trim()) {
        (Ok(pid), name) if !name.is_empty() => Ok(Some((pid, name.to_string()))),
        _ => {
            drop_garbage(path);
            Ok(None)
        }
    }
}

/// Drops a pid file that cannot name a pid and a wav: stale by definition.
fn drop_garbage(path: &Path) {
    let _ = std::fs::remove_file(path);
}

/// Writes the pid file (the pid, then the wav's file name) through a temporary file
/// put in place with `hard_link`: atomic — a concurrent `stop` never sees it
/// half-written — and it still fails with [`io::ErrorKind::AlreadyExists`] when
/// `ptt.pid` stands.
pub(super) fn write_pid(path: &Path, pid: u32, wav_name: &str) -> io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the pid file has no file name",
        ));
    };
    let tmp = path.with_file_name(format!("{name}.tmp"));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true).mode(0o600);
    let mut file = options.open(&tmp)?;
    file.write_all(pid.to_string().as_bytes())?;
    file.write_all(b"\n")?;
    file.write_all(wav_name.as_bytes())?;
    file.write_all(b"\n")?;
    std::fs::hard_link(&tmp, path)?;
    // The link is in place; a leftover temporary file is harmless — the next write
    // truncates it.
    let _ = std::fs::remove_file(&tmp);
    Ok(())
}

/// Takes the runtime directory's lock: an exclusive `File::lock` on `ptt.lock`, held
/// until the returned file is dropped. Start and stop run one after the other, so a
/// very quick press cannot have the two racing for the pid file.
pub(super) fn acquire_lock(dir: &Path) -> Result<std::fs::File, PttError> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).mode(0o600);
    let file = options.open(dir.join("ptt.lock"))?;
    file.lock()?;
    Ok(file)
}

/// Removes a file, ignoring "not found".
pub(super) fn remove_file(path: &Path) -> Result<(), PttError> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// The wav's length in bytes, `None` when it is missing.
pub(super) fn wav_len(path: &Path) -> Result<Option<u64>, PttError> {
    match std::fs::metadata(path) {
        Ok(metadata) => Ok(Some(metadata.len())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}
