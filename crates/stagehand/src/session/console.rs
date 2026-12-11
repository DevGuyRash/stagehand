//! Bounded reads and line framing for one owned side's rotating console.
use std::fs::{File, Metadata};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

pub(super) const CHUNK_BYTES: usize = 64 * 1024;
const LINE_BYTES: usize = 64 * 1024;
const BOUNDARY_BYTES: usize = 32;
const RESCUE_BYTES: u64 = 1 << 20;

#[cfg(unix)]
fn different_file(a: &Metadata, b: &Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    (a.dev(), a.ino()) != (b.dev(), b.ino())
}

// Game sessions require Linux. Keep the pure reader buildable elsewhere.
#[cfg(not(unix))]
fn different_file(_a: &Metadata, _b: &Metadata) -> bool {
    false
}

#[derive(Default)]
pub(super) struct Tail {
    // Keep the open basename generation pinned so its inode cannot be reused.
    file: Option<File>,
    offset: u64,
    boundary: [u8; BOUNDARY_BYTES],
    final_end: Option<u64>,
}

#[derive(Debug)]
pub(super) struct Chunk {
    pub len: usize,
    pub restarted: bool,
    pub more: bool,
}

impl Tail {
    /// Read one fixed chunk. Closing drains only the finite final snapshot, not concurrent appends.
    pub(super) fn poll(&mut self, path: &Path, bytes: &mut [u8; CHUNK_BYTES], closing: bool) -> io::Result<Chunk> {
        let mut file = match File::open(path) {
            Ok(file) => file,
            // The game hasn't opened its console yet. A previously opened console disappearing is a gap.
            Err(error) if error.kind() == io::ErrorKind::NotFound && self.file.is_none() && !closing => {
                return Ok(Chunk { len: 0, restarted: false, more: false });
            }
            Err(error) => return Err(error),
        };
        let meta = file.metadata()?;
        let replaced =
            self.file.as_ref().map(File::metadata).transpose()?.is_some_and(|old| different_file(&old, &meta));
        let mut restarted = replaced || meta.len() < self.offset;
        let known = self.offset.min(BOUNDARY_BYTES as u64) as usize;
        if !restarted && known > 0 {
            // Detect an observed copy/truncate-and-regrow seam before reusing any unfinished line.
            // Equal boundary bytes are not a checksum of all earlier bytes or unseen generations.
            let mut seen = [0; BOUNDARY_BYTES];
            file.seek(SeekFrom::Start(self.offset - known as u64))?;
            file.read_exact(&mut seen[..known])?;
            restarted = seen[..known] != self.boundary[BOUNDARY_BYTES - known..];
        }
        if self.final_end.is_some_and(|end| restarted || meta.len() != end) {
            return Err(io::Error::other("console changed during its final drain"));
        }
        let offset = if restarted { 0 } else { self.offset };
        let end = self.final_end.unwrap_or(meta.len());
        let wanted = (end - offset).min(CHUNK_BYTES as u64) as usize;
        let len = if wanted == 0 {
            0
        } else {
            file.seek(SeekFrom::Start(offset))?;
            let n = file.read(&mut bytes[..wanted])?;
            if n == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "console shrank within a read"));
            }
            n
        };
        if closing && file.metadata()?.len() != end {
            return Err(io::Error::other("console changed during its final drain"));
        }
        if restarted {
            self.boundary.fill(0);
        }
        let keep = len.min(BOUNDARY_BYTES);
        self.boundary.copy_within(keep.., 0);
        self.boundary[BOUNDARY_BYTES - keep..].copy_from_slice(&bytes[len - keep..len]);
        self.offset = offset + len as u64;
        self.file = Some(file);
        if closing {
            self.final_end = Some(end);
        }
        Ok(Chunk { len, restarted, more: self.offset < end })
    }
}

#[derive(Default)]
pub(super) struct Lines {
    pending: Vec<u8>,
    skipping: bool,
}

impl Lines {
    pub(super) fn uncertain(&mut self) {
        // If a later read resumes mid-line, never pass its suffix to the protocol parser.
        self.pending.clear();
        self.skipping = true;
    }

    pub(super) fn unfinished(&self) -> bool {
        self.skipping || !self.pending.is_empty()
    }

    pub(super) fn push(&mut self, bytes: &[u8], mut row: impl FnMut(&str), mut oversized: impl FnMut()) {
        for part in bytes.split_inclusive(|&byte| byte == b'\n') {
            let ended = part.ends_with(b"\n");
            let text = part.strip_suffix(b"\n").unwrap_or(part);
            if !self.skipping {
                let need = self.pending.len() + text.len();
                if need > LINE_BYTES {
                    self.uncertain();
                    oversized();
                } else if ended && self.pending.is_empty() {
                    row(String::from_utf8_lossy(text).trim_end_matches('\r'));
                } else {
                    if need > self.pending.capacity() {
                        let capacity = (self.pending.capacity() * 2).clamp(128, LINE_BYTES).max(need);
                        self.pending.reserve_exact(capacity - self.pending.len());
                    }
                    self.pending.extend_from_slice(text);
                    if ended {
                        row(String::from_utf8_lossy(&self.pending).trim_end_matches('\r'));
                        self.pending.clear();
                    }
                }
            }
            if ended {
                self.skipping = false;
            }
        }
    }
}

/// A bounded snapshot of the owned stdout, beginning only at a known line boundary.
pub(super) fn rescue_bytes(mut file: File) -> io::Result<Vec<u8>> {
    let len = file.metadata()?.len();
    let start = len.saturating_sub(RESCUE_BYTES);
    let mut previous = *b"\n";
    if start > 0 {
        file.seek(SeekFrom::Start(start - 1))?;
        file.read_exact(&mut previous)?;
    }
    let mut bytes = vec![0; (len - start) as usize];
    file.read_exact(&mut bytes)?;
    if previous[0] != b'\n' {
        let first = bytes.iter().position(|&b| b == b'\n').map_or(bytes.len(), |n| n + 1);
        bytes.drain(..first);
    }
    Ok(bytes)
}

pub(super) fn rescue_lines(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes
        .split_inclusive(|&b| b == b'\n')
        .filter_map(|row| row.strip_suffix(b"\n"))
        .filter(|row| row.len() <= LINE_BYTES)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn drains_large_snapshot_in_bounded_chunks_and_preserves_raw_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("console.txt");
        let mut file = File::create(&path).unwrap();
        let block = [0xA5u8; CHUNK_BYTES];
        for _ in 0..256 {
            file.write_all(&block).unwrap();
        }
        file.write_all(b"\nthen a real line\n").unwrap();
        let mut cursor = Tail::default();
        let mut data = [0; CHUNK_BYTES];
        let mut lines = Lines::default();
        let mut total = 0;
        let mut oversized = 0;
        let mut seen = Vec::new();
        loop {
            let got = cursor.poll(&path, &mut data, true).unwrap();
            assert!(!got.restarted);
            if total < 16 << 20 {
                assert_eq!(got.len, CHUNK_BYTES);
                assert_eq!(data, block);
            } else {
                assert_eq!(&data[..got.len], b"\nthen a real line\n");
            }
            total += got.len;
            lines.push(&data[..got.len], |s| seen.push(s.to_string()), || oversized += 1);
            assert!(lines.pending.capacity() <= LINE_BYTES);
            if !got.more {
                break;
            }
        }
        assert_eq!(total, (16 << 20) + 18);
        assert_eq!(seen, ["then a real line"]);
        assert_eq!(oversized, 1);
        assert!(!lines.unfinished());
    }

    #[test]
    fn oversized_row_never_parses_an_ack_prefix_or_suffix() {
        let mut lines = Lines::default();
        let mut bad = 0;
        let mut seen = Vec::new();
        lines.push(b"[STAGEHAND] ACK 54 ok tick cropped", |s| seen.push(s.to_string()), || bad += 1);
        for _ in 0..96 {
            lines.push(&[b'x'; 16 * 1024], |s| seen.push(s.to_string()), || bad += 1);
            assert!(lines.pending.capacity() <= LINE_BYTES);
        }
        assert!(lines.unfinished());
        lines.push(
            b"[STAGEHAND] ACK 56 ok tick stray-suffix\n[STAGEHAND] ACK 57 ok tick actual\n",
            |s| seen.push(s.to_string()),
            || bad += 1,
        );
        assert_eq!(bad, 1);
        assert_eq!(seen, ["[STAGEHAND] ACK 57 ok tick actual"]);
        assert!(!lines.unfinished());
    }

    #[test]
    fn normal_rows_preserve_crlf_utf8_and_exact_limit() {
        let mut lines = Lines::default();
        let mut out = Vec::new();
        let mut bad = 0;
        lines.push(b"[STAGEHAND] OBS 41 2 1.25 state\tLab Friend\xc2", |s| out.push(s.to_string()), || bad += 1);
        assert!(out.is_empty());
        lines.push(b"\xa0\r\n", |s| out.push(s.to_string()), || bad += 1);
        let mut exact = vec![b'x'; LINE_BYTES];
        exact.push(b'\n');
        lines.push(&exact, |s| out.push(s.to_string()), || bad += 1);
        assert_eq!(out[0], "[STAGEHAND] OBS 41 2 1.25 state\tLab Friend\u{a0}");
        assert_eq!(out[1].len(), LINE_BYTES);
        assert_eq!(bad, 0);
        assert!(!lines.unfinished());
    }

    #[cfg(unix)]
    #[test]
    fn bigger_replacement_does_not_splice_an_old_unterminated_row() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("console.txt");
        std::fs::write(&path, b"old partial").unwrap();
        let mut cursor = Tail::default();
        let mut bytes = [0; CHUNK_BYTES];
        assert_eq!(cursor.poll(&path, &mut bytes, false).unwrap().len, 11);
        std::fs::rename(&path, dir.path().join("console.old")).unwrap();
        let new = b"new generation longer than old\n";
        std::fs::write(&path, new).unwrap();
        let next = cursor.poll(&path, &mut bytes, false).unwrap();
        assert!(next.restarted);
        assert_eq!(&bytes[..next.len], new);
    }

    #[cfg(unix)]
    #[test]
    fn oversized_line_does_not_regain_an_ack_suffix_when_console_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("console.txt");
        std::fs::write(&path, vec![b'x'; LINE_BYTES + 1]).unwrap();
        let mut cursor = Tail::default();
        let mut bytes = [0; CHUNK_BYTES];
        let mut lines = Lines::default();
        let first = cursor.poll(&path, &mut bytes, false).unwrap();
        assert!(first.more);
        lines.push(&bytes[..first.len], |_| panic!("incomplete row"), || panic!("exact cap"));
        let pre = cursor.poll(&path, &mut bytes, false).unwrap();
        lines.push(&bytes[..pre.len], |_| panic!("incomplete row"), || ());
        assert!(lines.skipping);

        std::fs::rename(&path, dir.path().join("console.old")).unwrap();
        let new = b"[STAGEHAND] ACK 55 ok tick suffix-of-old-row\n[STAGEHAND] ACK 56 ok tick complete\n";
        std::fs::write(&path, new).unwrap();
        let next = cursor.poll(&path, &mut bytes, false).unwrap();
        assert!(next.restarted);
        assert_eq!(&bytes[..next.len], new);
        lines.uncertain();
        let mut seen = Vec::new();
        lines.push(&bytes[..next.len], |s| seen.push(s.to_string()), || panic!("not large"));
        assert_eq!(seen, ["[STAGEHAND] ACK 56 ok tick complete"]);
    }

    #[test]
    fn copy_truncate_regrowth_breaks_the_byte_seam() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("console.txt");
        std::fs::write(&path, b"old prefix without newline").unwrap();
        let mut cursor = Tail::default();
        let mut bytes = [0; CHUNK_BYTES];
        cursor.poll(&path, &mut bytes, false).unwrap();
        let new = b"new prefix with a much longer line\n";
        std::fs::write(&path, new).unwrap();
        let next = cursor.poll(&path, &mut bytes, false).unwrap();
        assert!(next.restarted);
        assert_eq!(&bytes[..next.len], new);
    }

    #[test]
    fn late_append_cannot_extend_a_final_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("console.txt");
        std::fs::write(&path, vec![b'x'; CHUNK_BYTES + 2]).unwrap();
        let mut cursor = Tail::default();
        let mut bytes = [0; CHUNK_BYTES];
        assert!(cursor.poll(&path, &mut bytes, true).unwrap().more);
        File::options().append(true).open(&path).unwrap().write_all(b"late\n").unwrap();
        assert_eq!(
            cursor.poll(&path, &mut bytes, true).unwrap_err().to_string(),
            "console changed during its final drain"
        );
    }

    #[test]
    fn rescue_excludes_a_window_suffix_and_a_half_written_eof_ack() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("stdout");
        let trail = b"[STAGEHAND] ACK 55 ok tick suffix\n[STAGEHAND] ACK 56 ok tick complete\n[STAGEHAND] ACK 57 ok tick truncated";
        let mut file = File::create(&path).unwrap();
        file.write_all(&vec![b'x'; RESCUE_BYTES as usize + 1 - trail.len()]).unwrap();
        file.write_all(trail).unwrap();
        let bytes = rescue_bytes(File::open(&path).unwrap()).unwrap();
        let found: Vec<_> = rescue_lines(&bytes).collect();
        assert_eq!(found, [b"[STAGEHAND] ACK 56 ok tick complete".as_slice()]);
    }

    #[test]
    fn rescue_keeps_a_window_start_at_an_exact_delimiter() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("stdout");
        let mut file = File::create(&path).unwrap();
        file.write_all(b"old\n").unwrap();
        file.write_all(b"[STAGEHAND] ACK 55 ok tick exact\n").unwrap();
        let len = file.metadata().unwrap().len();
        file.set_len(RESCUE_BYTES + 4).unwrap();
        assert_eq!(len, 37);
        let bytes = rescue_bytes(File::open(&path).unwrap()).unwrap();
        let found: Vec<_> = rescue_lines(&bytes).collect();
        assert_eq!(found, [b"[STAGEHAND] ACK 55 ok tick exact".as_slice()]);
    }
}
