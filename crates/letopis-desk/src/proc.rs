//! Whether a pid is a live `pw-record` writing `wav`: `/proc/<pid>/cmdline` exists, is
//! non-empty (a zombie's is empty), its first NUL-separated entry, taken as a path, has
//! the file name `pw-record`, and its last entry is exactly `wav` — a pid reused by
//! another program is never taken for the recorder. The stop wait loop uses
//! [`Procfs::is_recorder`], never bare existence.

use std::path::Path;

/// The `/proc` seam the recorder reads through.
pub trait Procfs: Send + Sync {
    /// Whether `pid` is a live `pw-record` process writing `wav`.
    fn is_recorder(&self, pid: u32, wav: &Path) -> bool;
}

/// The real `/proc`.
#[derive(Debug, Default)]
pub struct RealProcfs;

impl Procfs for RealProcfs {
    fn is_recorder(&self, pid: u32, wav: &Path) -> bool {
        match std::fs::read(format!("/proc/{pid}/cmdline")) {
            Ok(raw) => cmdline_is_recorder(&raw, wav),
            // No such pid (or no read access): not a recorder.
            Err(_) => false,
        }
    }
}

/// Whether a `/proc/<pid>/cmdline` blob is a live `pw-record` writing `wav`: the blob
/// is NUL-separated (a zombie's is empty), the first entry is a path whose file name
/// must be `pw-record`, and the last entry must be `wav` byte for byte.
pub fn cmdline_is_recorder(raw: &[u8], wav: &Path) -> bool {
    let entries: Vec<&[u8]> = raw
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
        .collect();
    let Some(&first) = entries.first() else {
        return false;
    };
    let name_ok = {
        let os: &std::ffi::OsStr = std::os::unix::ffi::OsStrExt::from_bytes(first);
        Path::new(os)
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name == "pw-record")
    };
    let Some(&last) = entries.last() else {
        return false;
    };
    name_ok && last == wav.to_string_lossy().as_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_zombie_counts_as_stopped() {
        let wav = Path::new("/run/letopis-desk/rec-1.wav");
        // A zombie's cmdline is empty: not a recorder. So is a name that only looks
        // right, and any program that is not pw-record — a reused pid — even with the
        // wav as its last argument.
        assert!(!cmdline_is_recorder(b"", wav));
        assert!(!cmdline_is_recorder(b"\0", wav));
        assert!(!cmdline_is_recorder(b"pw-recorder\0", wav));
        assert!(!cmdline_is_recorder(
            b"cat\0/run/letopis-desk/rec-1.wav\0",
            wav
        ));
        // sh -c with pw-record inside: argv[0] is sh, not the recorder.
        assert!(!cmdline_is_recorder(b"sh\0-c\0pw-record\0", wav));
        // pw-record on another wav is not this recording's recorder.
        assert!(!cmdline_is_recorder(
            b"pw-record\0/run/letopis-desk/rec-2.wav\0",
            wav
        ));
        // The real names, writing the wav: recorders, bare and with arguments.
        assert!(cmdline_is_recorder(
            b"pw-record\0/run/letopis-desk/rec-1.wav\0",
            wav
        ));
        assert!(cmdline_is_recorder(
            b"/usr/bin/pw-record\0--rate\0--channels\0/run/letopis-desk/rec-1.wav\0",
            wav
        ));
    }

    #[test]
    fn the_real_procfs_says_no_for_this_process() {
        let wav = Path::new("/run/letopis-desk/rec-1.wav");
        // The test binary's own cmdline is not pw-record, and pid 0 has no /proc entry.
        assert!(!RealProcfs.is_recorder(std::process::id(), wav));
        assert!(!RealProcfs.is_recorder(0, wav));
    }
}
