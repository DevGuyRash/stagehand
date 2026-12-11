//! On-demand evidence from one already-owned Xvfb framebuffer, without opening an X connection.

use super::guard;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::ffi::{CStr, CString};
use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

const XWD_HEADER: usize = 100;
const MAX_FRAME: u64 = 64 * 1024 * 1024;

const MAGIC_COOKIE: &[u8] = b"MIT-MAGIC-COOKIE-1";
const SERVER_AUTH: &CStr = c"server-xauthority";
const CLIENT_AUTH: &CStr = c"client-xauthority";

fn private_dir(path: &Path) -> io::Result<()> {
    DirBuilder::new().mode(0o700).create(path)
}

fn isolate_env(command: &mut Command, runtime: &Path) {
    command
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("WAYLAND_SOCKET")
        .env_remove("XAUTHLOCALHOSTNAME")
        .env("XDG_RUNTIME_DIR", runtime)
        .env("XDG_SESSION_TYPE", "x11")
        .env("XAUTHORITY", runtime.join("no-host-authority"));
}

pub(super) fn no_display_env(command: &mut Command, runtime: &Path) -> Result<()> {
    private_dir(runtime)?;
    isolate_env(command, runtime);
    Ok(())
}

fn write_authority(dir: &File, name: &CStr, number: &str, cookie: &[u8; 16]) -> io::Result<()> {
    let mut file = open_file(dir, name, libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY, 0o600)?;
    // libXau FamilyWild matches the local hostname for any transport. The client record has only its own
    // display number. Xvfb's server-side loader uses protocol and cookie, not the number (not yet allocated).
    file.write_all(&u16::MAX.to_be_bytes())?;
    for field in [b"".as_slice(), number.as_bytes(), MAGIC_COOKIE, cookie] {
        file.write_all(&(field.len() as u16).to_be_bytes())?;
        file.write_all(field)?;
    }
    Ok(())
}

fn open_dir(path: &Path) -> Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
        .with_context(|| format!("open private directory {}", path.display()))
}

fn open_file(dir: &File, name: &CStr, flags: libc::c_int, mode: libc::mode_t) -> io::Result<File> {
    // SAFETY: Both the directory fd and the NUL-terminated name stay alive through the call.
    let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags | libc::O_CLOEXEC | libc::O_NOFOLLOW, mode) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat returned a fresh owned fd.
    Ok(unsafe { File::from_raw_fd(fd) })
}

pub(super) fn check_window((w, h): (u32, u32)) -> Result<()> {
    let bytes = u64::from(w).checked_mul(u64::from(h)).and_then(|pixels| pixels.checked_mul(4));
    ensure!(
        (1..=u32::from(u16::MAX)).contains(&w)
            && (1..=u32::from(u16::MAX)).contains(&h)
            && bytes.is_some_and(|n| n <= MAX_FRAME - 4096),
        "--screenshots needs a window whose XWD framebuffer fits the 64 MiB capture limit"
    );
    Ok(())
}

/// The privately created lease is passed only to the Xvfb that owns it. It is not part of the saved evidence.
pub(super) struct Lease {
    dir: File,
    temp: tempfile::TempDir,
}

impl Lease {
    pub fn new() -> Result<Self> {
        let temp = tempfile::Builder::new()
            .prefix("stagehand-fb-")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()?;
        let dir = open_dir(temp.path())?;
        ensure!(dir.metadata()?.mode() & 0o077 == 0, "Xvfb's framebuffer directory is not private");
        private_dir(&temp.path().join("runtime"))?;
        Ok(Self { dir, temp })
    }

    pub fn path(&self) -> &Path {
        self.temp.path()
    }

    pub fn configure_server(&self, command: &mut Command) -> Result<[u8; 16]> {
        let mut cookie = [0; 16];
        File::open("/dev/urandom")?.read_exact(&mut cookie).context("generate a private Xvfb cookie")?;
        write_authority(&self.dir, SERVER_AUTH, "", &cookie).context("write Xvfb's authentication record")?;
        isolate_env(command, &self.path().join("runtime"));
        command.arg("-fbdir").arg(self.path()).arg("-auth").arg(self.path().join("server-xauthority"));
        Ok(cookie)
    }

    pub fn authorize_client(&self, display: u32, cookie: &[u8; 16]) -> Result<()> {
        write_authority(&self.dir, CLIENT_AUTH, &display.to_string(), cookie)
            .context("write the authority for this client display")
    }

    pub fn pin(self, display: u32, pid: u32, size: (u32, u32)) -> Result<Frame> {
        let started = guard::start_time(pid).context("Xvfb ended before its framebuffer was pinned")?;
        let file = open_file(&self.dir, c"Xvfb_screen0", libc::O_RDONLY | libc::O_NONBLOCK, 0)
            .context("open Xvfb's own screen-0 framebuffer")?;
        let meta = file.metadata()?;
        ensure!(
            meta.is_file() && meta.nlink() == 1 && meta.uid() == self.dir.metadata()?.uid(),
            "Xvfb's framebuffer is not its own regular file"
        );
        Ok(Frame { file, _lease: self, display, pid, started, size })
    }
}

pub(super) struct Frame {
    file: File,
    _lease: Lease,
    display: u32,
    pid: u32,
    started: u64,
    size: (u32, u32),
}

impl Frame {
    pub fn configure_client(&self, command: &mut Command) {
        isolate_env(command, &self._lease.path().join("runtime"));
        command
            .env("DISPLAY", format!(":{}", self.display))
            .env("XAUTHORITY", self._lease.path().join("client-xauthority"));
    }

    pub fn capture(&self) -> Result<Vec<u8>> {
        self.check_owner()?;
        let file_len = self.file.metadata()?.len();
        let mut header = [0; XWD_HEADER];
        self.file.read_exact_at(&mut header, 0).context("read the XWD header")?;
        let len = frame_length(&header, file_len, self.size)?;
        let mut bytes = vec![0; len];
        self.file.read_exact_at(&mut bytes, 0).context("read the complete XWD framebuffer")?;
        ensure!(
            bytes[..XWD_HEADER] == header && self.file.metadata()?.len() == file_len,
            "XWD layout changed during capture"
        );
        let name_end = u32::from_be_bytes(header[..4].try_into().expect("the header size")) as usize;
        ensure!(bytes[XWD_HEADER..name_end].contains(&0), "XWD window name is not terminated");
        self.check_owner()?;
        Ok(bytes)
    }

    fn check_owner(&self) -> Result<()> {
        ensure!(guard::start_time(self.pid) == Some(self.started), "the framebuffer's Xvfb has ended");
        let pinned = self.file.metadata()?;
        let path = std::fs::symlink_metadata(self._lease.path().join("Xvfb_screen0"))?;
        ensure!(
            pinned.nlink() == 1 && path.is_file() && (path.dev(), path.ino()) == (pinned.dev(), pinned.ino()),
            "the pinned Xvfb framebuffer was replaced or unlinked"
        );
        Ok(())
    }
}

/// XWD metadata is big-endian even on a little-endian X server. Do not decode or transform the pixels.
fn frame_length(h: &[u8; XWD_HEADER], file_len: u64, (w, hgt): (u32, u32)) -> Result<usize> {
    let field = |i: usize| -> u32 {
        let start = i * 4;
        u32::from_be_bytes(h[start..start + 4].try_into().expect("one field"))
    };
    let header_size = u64::from(field(0));
    let stride = u64::from(field(12));
    let colors = u64::from(field(19));
    ensure!(
        (101..=file_len).contains(&header_size)
            && field(1) == 7
            && field(2) == 2
            && field(3) == 24
            && (field(4), field(5)) == (w, hgt)
            && (field(20), field(21)) == (w, hgt)
            && w > 0
            && hgt > 0
            && field(6) == 0
            && field(7) <= 1
            && field(8) == 32
            && field(9) <= 1
            && field(10) == 32
            && field(11) == 32
            && stride == u64::from(w) * 4
            && matches!(field(13), 4 | 5)
            && (field(14), field(15), field(16), field(17)) == (0xff0000, 0xff00, 0xff, 8)
            && colors <= field(18).into()
            && colors <= 256,
        "unrecognized XWD layout or wrong screen geometry"
    );
    let pixels = stride.checked_mul(u64::from(hgt)).context("XWD pixel size overflow")?;
    let expected = (header_size + colors * 12).checked_add(pixels).context("XWD file size overflow")?;
    ensure!(expected == file_len && expected <= MAX_FRAME, "XWD framebuffer is incomplete or above the 64 MiB limit");
    Ok(expected as usize)
}

pub(super) struct Staged {
    file: File,
    bytes: usize,
    sha256: String,
}

pub(super) struct Output {
    path: PathBuf,
    dir: File,
    next: u64,
}

impl Output {
    pub fn new(evidence: &Path) -> Result<Self> {
        let path = evidence.join("screenshots");
        private_dir(&path)?;
        let dir = open_dir(&path)?;
        let output = Self { path, dir, next: 1 };
        // Refuse before launching the game if this evidence filesystem cannot stage anonymous artifacts.
        output.open_staging()?;
        Ok(output)
    }

    fn open_staging(&self) -> Result<File> {
        open_file(&self.dir, c".", libc::O_WRONLY | libc::O_TMPFILE, 0o600)
            .context("the screenshot evidence filesystem needs Linux anonymous temporary file support")
    }

    pub fn stage(&self, bytes: &[u8]) -> Result<Staged> {
        self.check_directory()?;
        let mut file = self.open_staging()?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(Staged { file, bytes: bytes.len(), sha256: crate::package::hex(&Sha256::digest(bytes)) })
    }

    pub fn publish(&mut self, client: u32, frame: &Frame, staged: Staged) -> Result<Value> {
        self.check_directory()?;
        let leaf = format!("client{client}-{:06}.xwd", self.next);
        self.next = self.next.checked_add(1).context("no screenshot names left")?;
        let final_name = CString::new(leaf.as_str())?;
        let locked_inode = CString::new(format!("/proc/self/fd/{}", staged.file.as_raw_fd()))?;
        // SAFETY: Both names and FDs stay alive; Linux follows procfs's descriptor link to the unnamed
        // inode we wrote. No mutable source filename and no replacement choice are involved.
        let status = unsafe {
            libc::linkat(
                libc::AT_FDCWD,
                locked_inode.as_ptr(),
                self.dir.as_raw_fd(),
                final_name.as_ptr(),
                libc::AT_SYMLINK_FOLLOW,
            )
        };
        if status != 0 {
            return Err(io::Error::last_os_error())
                .context("publish the staged screenshot descriptor without overwriting");
        }
        self.check_directory()?;
        let linked = open_file(&self.dir, &final_name, libc::O_PATH, 0)?.metadata()?;
        let pinned = staged.file.metadata()?;
        ensure!(
            linked.is_file() && (linked.dev(), linked.ino()) == (pinned.dev(), pinned.ino()),
            "the published screenshot changed"
        );
        Ok(json!({
            "client": format!("client{client}"), "display": format!(":{}", frame.display),
            "format": "xwd", "path": format!("screenshots/{leaf}"), "bytes": staged.bytes,
            "width": frame.size.0, "height": frame.size.1, "sha256": staged.sha256,
        }))
    }

    fn check_directory(&self) -> Result<()> {
        let path = std::fs::symlink_metadata(&self.path)?;
        let pinned = self.dir.metadata()?;
        ensure!(
            path.is_dir() && (path.dev(), path.ino()) == (pinned.dev(), pinned.ino()),
            "the screenshot evidence directory changed"
        );
        Ok(())
    }
}

pub(super) fn display_number(line: &str) -> Option<u32> {
    let digits = line.strip_suffix('\n')?;
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())).then(|| digits.parse().ok()).flatten()
}

pub(super) fn client_target(line: &str) -> Option<u32> {
    let mut words = line.split_whitespace();
    if words.next()? != "screenshot" {
        return None;
    }
    let argument = words.next()?;
    let number = argument.strip_prefix("client")?.parse::<u32>().ok()?;
    (words.next().is_none() && argument == format!("client{number}")).then_some(number)
}

pub(super) fn failure(code: &str, reason: impl std::fmt::Display) -> (bool, String) {
    (false, json!({ "code": code, "reason": reason.to_string() }).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    fn frame_bytes(pixel: u8) -> Vec<u8> {
        let fields =
            [160_u32, 7, 2, 24, 2, 1, 0, 0, 32, 0, 32, 32, 8, 4, 0xff0000, 0xff00, 0xff, 8, 256, 256, 2, 1, 0, 0, 0];
        let mut bytes: Vec<_> = fields.into_iter().flat_map(u32::to_be_bytes).collect();
        bytes.resize(160 + 256 * 12, 0);
        bytes.extend_from_slice(&[pixel; 8]);
        bytes
    }

    fn lease_with(bytes: &[u8]) -> Lease {
        let lease = Lease::new().unwrap();
        fs::write(lease.path().join("Xvfb_screen0"), bytes).unwrap();
        lease
    }

    #[test]
    fn authority_records_keep_each_x_client_on_its_own_display() {
        let lease = lease_with(&frame_bytes(7));
        let other_lease = lease_with(&frame_bytes(8));
        let mut server = Command::new("not-started-Xvfb");
        let cookie = lease.configure_server(&mut server).unwrap();
        assert_ne!(cookie, [0; 16]);
        assert_ne!(cookie, other_lease.configure_server(&mut Command::new("not-started-Xvfb")).unwrap());
        lease.authorize_client(137, &cookie).unwrap();
        let record = |name: &str, leading: &[u8]| {
            let path = lease.path().join(name);
            let mut expected = leading.to_vec();
            expected.extend_from_slice(b"\0\x12MIT-MAGIC-COOKIE-1\0\x10");
            expected.extend_from_slice(&cookie);
            assert_eq!(fs::read(&path).unwrap(), expected);
            assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);
        };
        record("server-xauthority", b"\xff\xff\0\0\0\0");
        record("client-xauthority", b"\xff\xff\0\0\0\x03137");
        assert_eq!(fs::read_dir(lease.path().join("runtime")).unwrap().count(), 0);
        assert_eq!(lease.path().join("runtime").metadata().unwrap().mode() & 0o777, 0o700);
        assert!(server.get_args().any(|arg| arg == "-auth"));
    }

    #[test]
    fn request_and_display_ids_cannot_choose_a_display_or_a_file() {
        assert_eq!(client_target("screenshot client0"), Some(0));
        for line in [
            "screenshot",
            "screenshot :0",
            "screenshot client00",
            "screenshot client1 /tmp/x",
            "screenshot client-1",
            "other client0",
            "screenshot client1 --display=:0",
        ] {
            assert!(client_target(line).is_none(), "{line:?}");
        }
        assert_eq!(display_number("12\n"), Some(12));
        for reply in ["", "+12\n", ":12\n", "12.0\n", "12", "12 \n", "4294967296\n"] {
            assert!(display_number(reply).is_none(), "{reply:?}");
        }
    }

    #[test]
    fn a_frame_is_pinned_read_only_and_cannot_follow_a_replacement() {
        let original = frame_bytes(7);
        let lease = lease_with(&original);
        let path = lease.path().join("Xvfb_screen0");
        let frame = lease.pin(1234, std::process::id(), (2, 1)).unwrap();
        assert_eq!(frame.capture().unwrap(), original);
        assert!(frame.file.write_at(b"changed", 0).is_err(), "framebuffer fd was writable");
        fs::rename(&path, path.with_file_name("old")).unwrap();
        fs::write(&path, frame_bytes(9)).unwrap();
        let error = frame.capture().unwrap_err().to_string();
        assert!(error.contains("replaced"), "{error}");
        assert_eq!(fs::read(path).unwrap(), frame_bytes(9));
    }

    #[test]
    fn a_frame_refuses_nonregular_sources_without_following_or_waiting() {
        let other = tempfile::TempDir::new().unwrap();
        let payload = other.path().join("unrelated");
        fs::write(&payload, frame_bytes(10)).unwrap();
        let links = Lease::new().unwrap();
        symlink(&payload, links.path().join("Xvfb_screen0")).unwrap();
        assert!(links.pin(42, std::process::id(), (2, 1)).is_err());
        let hard_links = Lease::new().unwrap();
        fs::hard_link(&payload, hard_links.path().join("Xvfb_screen0")).unwrap();
        assert!(hard_links.pin(42, std::process::id(), (2, 1)).is_err());

        let pipes = Lease::new().unwrap();
        use std::os::unix::ffi::OsStrExt;
        let fifo = CString::new(pipes.path().join("Xvfb_screen0").as_os_str().as_bytes()).unwrap();
        // SAFETY: A test-only path in a private temporary directory.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        assert!(pipes.pin(42, std::process::id(), (2, 1)).is_err());
        assert_eq!(fs::read(&payload).unwrap(), frame_bytes(10));
    }

    #[test]
    fn a_frame_refuses_stale_owner_truncation_wrong_geometry_and_bad_header() {
        let data = frame_bytes(7);
        let mut stale = lease_with(&data).pin(40, std::process::id(), (2, 1)).unwrap();
        stale.started += 1;
        assert!(stale.capture().unwrap_err().to_string().contains("Xvfb has ended"));
        let wrong_geometry = lease_with(&data).pin(50, std::process::id(), (40, 32)).unwrap();
        assert!(wrong_geometry.capture().is_err());
        let truncated = lease_with(&data[..data.len() - 1]).pin(60, std::process::id(), (2, 1)).unwrap();
        assert!(truncated.capture().is_err());
        for (word, invalid) in [(1, 99_u32), (7, 2), (8, 16), (9, 2), (10, 16), (12, 4), (13, 3), (14, 0), (17, 7)] {
            let mut bad = data.clone();
            bad[word * 4..word * 4 + 4].copy_from_slice(&invalid.to_be_bytes());
            let incorrect = lease_with(&bad).pin(70, std::process::id(), (2, 1)).unwrap();
            assert!(incorrect.capture().is_err(), "invalid XWD word {word} was accepted");
        }
        let mut no_name_terminator = data.clone();
        no_name_terminator[XWD_HEADER..160].fill(b'X');
        let wrong_name = lease_with(&no_name_terminator).pin(70, std::process::id(), (2, 1)).unwrap();
        assert!(wrong_name.capture().is_err());

        let big = lease_with(&data);
        let path = big.path().join("Xvfb_screen0");
        File::options().write(true).open(path).unwrap().set_len(MAX_FRAME + 1).unwrap();
        assert!(big.pin(71, std::process::id(), (2, 1)).unwrap().capture().is_err());
    }

    #[test]
    fn an_artifact_is_complete_has_the_reported_digest_and_cannot_overwrite() {
        let evidence = tempfile::TempDir::new().unwrap();
        let data = frame_bytes(12);
        let frame = lease_with(&data).pin(900, std::process::id(), (2, 1)).unwrap();
        let mut output = Output::new(evidence.path()).unwrap();
        let staged = output.stage(&frame.capture().unwrap()).unwrap();
        assert_eq!(fs::read_dir(evidence.path().join("screenshots")).unwrap().count(), 0);
        let metadata = staged.file.metadata().unwrap();
        assert_eq!(metadata.nlink(), 0);
        let resolved = output.publish(1, &frame, staged).unwrap();
        let path = resolved["path"].as_str().unwrap();
        assert_eq!(path, "screenshots/client1-000001.xwd");
        assert_eq!(resolved["format"], "xwd");
        assert_eq!(resolved["display"], ":900");
        assert_eq!(resolved["width"], 2);
        assert_eq!(resolved["height"], 1);
        assert_eq!(resolved["bytes"], data.len());
        assert_eq!(resolved["sha256"], "752c162e684e5e0b1774d8e78a2218b2af2280169f1ce7d2d19fac3afb140032");
        let artifact = evidence.path().join(path);
        assert_eq!(fs::read(&artifact).unwrap(), data);
        let linked = artifact.metadata().unwrap();
        assert_eq!((linked.dev(), linked.ino()), (metadata.dev(), metadata.ino()));

        let other = evidence.path().join("must-not-overwrite");
        fs::write(&other, b"original").unwrap();
        symlink(&other, evidence.path().join("screenshots/client1-000002.xwd")).unwrap();
        assert!(output.publish(1, &frame, output.stage(&data).unwrap()).is_err());
        assert_eq!(fs::read(&other).unwrap(), b"original");
        let staged = output.stage(&data).unwrap();
        drop(staged); // A session health failure here can abandon the copy with no file to clean up.
        assert_eq!(fs::read_dir(evidence.path().join("screenshots")).unwrap().count(), 2);
    }
}
