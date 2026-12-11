//! A no-display client's two OSMesa aliases, from discovery to the guarded command.
//! A verifier may require a no-load, fail-closed handoff. The independent verifier, NOT the hashes here,
//! establishes provenance and the effective non-alias search; JVM mappings still need a runtime witness.
//! The loader still opens by name after this last observation, not by a pinned file descriptor.

use crate::package::hex;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::fs::{self, Metadata};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const NAMES: [&str; 2] = ["libOSMesa.so.8", "libOSMesa.so"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Identity(u64, u64);

fn identity(meta: &Metadata) -> Result<Identity> {
    ensure!(meta.ino() != 0, "unknown file identity");
    Ok(Identity(meta.dev(), meta.ino()))
}

fn directory(path: &Path) -> Result<Identity> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(meta.is_dir() && path.canonicalize()? == path, "expected the original directory: {}", path.display());
    identity(&meta)
}

// Replacing a file, changing it in place, or recreating an alias need not change the spelling of its path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp(Identity, u64, i64, i64);

fn stamp(meta: Metadata) -> Result<Stamp> {
    Ok(Stamp(identity(&meta)?, meta.len(), meta.ctime(), meta.ctime_nsec()))
}

fn regular(path: &Path) -> Result<Stamp> {
    let meta = fs::metadata(path).with_context(|| format!("resolve {}", path.display()))?;
    ensure!(meta.is_file() && meta.len() > 0, "expected a regular renderer image");
    stamp(meta)
}

fn link(path: &Path) -> Result<Stamp> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(meta.is_symlink(), "expected a symbolic link: {}", path.display());
    stamp(meta)
}

pub(super) struct Image {
    path: PathBuf,
    file: Stamp,
}

impl Image {
    /// Only the isolated Steam staging root, not other user libraries, a VDF or the system loader.
    pub(super) fn pinned(expected: &str, game: &Path) -> Result<Self> {
        ensure!(
            game.is_absolute()
                && game.canonicalize()? == game
                && game.to_str().is_some_and(|p| !p.contains([':', ';', '$'])),
            "unexpected game search path"
        );
        ensure!(
            !std::env::vars_os()
                .any(|(key, _)| { key.as_encoded_bytes().starts_with(b"LD_") || key == "GLIBC_TUNABLES" }),
            "witnessed launch requires a clean loader environment"
        );
        let root = PathBuf::from(std::env::var_os("HOME").context("HOME")?).join(".local/share/Steam");
        ensure!(root.is_absolute() && root.canonicalize()? == root, "unexpected Steam staging root");
        let choices = super::agent::osmesa_candidates(&[root]);
        let [path] = choices.as_slice() else {
            anyhow::bail!("expected exactly one staged Steam runtime with OSMesa");
        };
        let image = Self::selected(path.clone())?;
        image.check_bytes(expected)?;
        Ok(image)
    }

    fn check_bytes(&self, expected: &str) -> Result<()> {
        let target = self.path.canonicalize()?;
        let valid = |p: &Path| {
            p.file_name().and_then(|s| s.to_str()).and_then(|s| s.strip_prefix(NAMES[0])).is_some_and(|s| {
                s.is_empty()
                    || s.strip_prefix('.')
                        .is_some_and(|r| r.split('.').all(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit())))
            })
        };
        ensure!(
            self.path.parent() == target.parent() && valid(&self.path) && valid(&target),
            "unexpected renderer location"
        );
        ensure!(self.file.1 <= 512 * 1024 * 1024, "renderer exceeds inspection bound");
        let mut input =
            fs::File::options().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(&target)?;
        ensure!(stamp(input.metadata()?)? == self.file, "renderer replaced before hashing");
        let mut hash = Sha256::new();
        let mut buffer = [0u8; 64 * 1024];
        let mut remaining = self.file.1;
        while remaining > 0 {
            super::Interrupted::check()?;
            let size = remaining.min(buffer.len() as u64) as usize;
            input.read_exact(&mut buffer[..size])?;
            hash.update(&buffer[..size]);
            remaining -= size as u64;
        }
        ensure!(
            input.read(&mut buffer[..1])? == 0
                && stamp(input.metadata()?)? == self.file
                && regular(&self.path)? == self.file
                && self.path.canonicalize()? == target,
            "renderer changed while hashing"
        );
        ensure!(hex(&hash.finalize()) == expected, "staged renderer SHA-256 does not match");
        Ok(())
    }

    pub(super) fn selected(path: PathBuf) -> Result<Self> {
        ensure!(path.is_absolute(), "renderer path is relative");
        Ok(Self { file: regular(&path)?, path })
    }

    pub(super) fn bind(self, evidence: &Path) -> Result<Renderer<'_>> {
        let name = evidence.to_str().context("non-UTF-8 evidence path")?;
        ensure!(!name.contains([':', ';', '$']), "loader syntax in the renderer directory name");
        Ok(Renderer { image: self, evidence, owner: directory(evidence)? })
    }
}

pub(super) struct Renderer<'a> {
    image: Image,
    evidence: &'a Path,
    owner: Identity,
}

impl Renderer<'_> {
    pub(super) fn install(&self, n: u32, java: &mut Command, game_path: &str) -> Result<Aliases<'_>> {
        ensure!(directory(self.evidence)? == self.owner, "evidence directory changed");
        let dir = self.evidence.join(format!("client{n}-gl"));
        fs::DirBuilder::new().mode(0o700).create(&dir).context("create a new renderer directory")?;
        let folder = directory(&dir)?;
        let install = |name: &str| -> Result<Stamp> {
            let path = dir.join(name);
            symlink(&self.image.path, &path)?;
            link(&path)
        };
        let links = [install(NAMES[0])?, install(NAMES[1])?];
        let search = OsString::from(format!("{}:{game_path}", dir.display()));
        java.env("LD_LIBRARY_PATH", &search);
        Ok(Aliases { renderer: self, dir, folder, links, search })
    }
}

pub(super) struct Aliases<'a> {
    renderer: &'a Renderer<'a>,
    dir: PathBuf,
    folder: Identity,
    links: [Stamp; 2],
    search: OsString,
}

struct Seen {
    owner: Identity,
    folder: Identity,
    names: Vec<OsString>,
    links: [(Stamp, OsString, Stamp); 2],
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    v: u8,
    request_sha256: String,
    evidence_sha256: String,
}

// The containing directory belongs to this fresh run. Files exchanged with its trusted owner
// are bounded regular files published atomically, never executable paths or shell instructions.
fn read_small(path: &Path) -> Result<(Stamp, Vec<u8>)> {
    let m = fs::symlink_metadata(path)?;
    ensure!(
        m.is_file() && m.nlink() == 1 && m.mode() & 0o022 == 0 && (1..=1024).contains(&m.len()),
        "invalid renderer witness file"
    );
    let before = stamp(m)?;
    let f = fs::File::options().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path)?;
    ensure!(stamp(f.metadata()?)? == before, "renderer witness replaced");
    let mut bytes = Vec::new();
    (&f).take(1025).read_to_end(&mut bytes)?;
    ensure!(
        stamp(f.metadata()?)? == before
            && stamp(fs::symlink_metadata(path)?)? == before
            && bytes.len() as u64 == before.1,
        "renderer witness changed"
    );
    Ok((before, bytes))
}

pub(super) struct Witness {
    request: PathBuf,
    response: PathBuf,
    sent: (Stamp, Vec<u8>),
    received: (Stamp, Vec<u8>),
    deadline: Instant,
}

impl Witness {
    // Logging and health checks may block after the challenge was answered. The original deadline
    // and both file identities still bind the decision directly before the guarded spawn.
    pub(super) fn recheck(&self) -> Result<()> {
        ensure!(
            read_small(&self.request)? == self.sent && read_small(&self.response)? == self.received,
            "renderer handoff changed"
        );
        ensure!(Instant::now() < self.deadline, "late renderer witness");
        Ok(())
    }
}

impl Aliases<'_> {
    /// This is a synchronization point, NOT a cryptographic authentication protocol.
    /// Only a trusted, independently isolated controller may have write access to the evidence.
    pub(super) fn witness(
        &self,
        command: &Command,
        expected: &str,
        mut health: impl FnMut() -> Result<()>,
    ) -> Result<(Value, Witness)> {
        health()?;
        self.verify(command)?;
        let image = &self.renderer.image;
        let owner = self.renderer.evidence;
        let request = owner.join("renderer-request.json");
        let response = owner.join("renderer-receipt.json");
        ensure!(
            matches!(fs::symlink_metadata(&response), Err(e) if e.kind() == std::io::ErrorKind::NotFound),
            "pre-existing or unreadable renderer receipt"
        );
        let Stamp(Identity(dev, ino), len, changed, nanos) = image.file;
        let bytes = serde_json::to_vec(&json!({
            "v": 1, "nonce": super::token()?, "pid": std::process::id(), "client": 0,
            "image_sha256": expected, "image_id": [dev, ino, len], "ctime": [changed, nanos],
            "selected_sha256": hex(&Sha256::digest(image.path.as_os_str().as_encoded_bytes())),
            "search_sha256": hex(&Sha256::digest(self.search.as_encoded_bytes())),
        }))?;
        let request_sha256 = hex(&Sha256::digest(&bytes));
        let mut staged = tempfile::NamedTempFile::new_in(owner)?;
        staged.write_all(&bytes)?;
        staged.as_file().sync_all()?;
        let deadline = Instant::now() + Duration::from_secs(5);
        staged.persist_noclobber(&request)?;
        loop {
            health()?;
            ensure!(Instant::now() < deadline, "renderer witness timed out before client launch");
            match fs::symlink_metadata(&response) {
                Ok(_) => break,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => std::thread::sleep(Duration::from_millis(20)),
                Err(e) => return Err(e.into()),
            }
        }
        // Only a receipt tied to this attempt and a separately retained verifier record can be correlated.
        let sent = read_small(&request)?;
        ensure!(sent.1 == bytes, "renderer request changed");
        let received = read_small(&response)?;
        let receipt: Receipt = serde_json::from_slice(&received.1).context("decode renderer receipt")?;
        ensure!(
            receipt.v == 1
                && receipt.request_sha256 == request_sha256
                && receipt.evidence_sha256 != expected
                && receipt.evidence_sha256 != request_sha256
                && receipt.evidence_sha256.len() == 64
                && receipt.evidence_sha256.bytes().any(|c| c != b'0')
                && receipt.evidence_sha256.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "renderer receipt does not match this attempt"
        );
        image.check_bytes(expected)?;
        let witness = Witness { request, response, sent, received, deadline };
        health()?;
        self.verify(command)?;
        witness.recheck()?;
        Ok((
            json!({"request_sha256": request_sha256, "evidence_sha256": receipt.evidence_sha256, "image_sha256": expected}),
            witness,
        ))
    }

    fn observe(&self) -> Result<Seen> {
        let owner = directory(self.renderer.evidence)?;
        let folder = directory(&self.dir)?;
        ensure!(owner == self.renderer.owner && folder == self.folder, "renderer directory changed");
        let names =
            fs::read_dir(&self.dir)?.take(3).map(|e| e.map(|e| e.file_name())).collect::<std::io::Result<_>>()?;
        let read = |name: &str| -> Result<_> {
            let path = self.dir.join(name);
            let before = link(&path)?;
            let text = fs::read_link(&path)?.into_os_string();
            ensure!(text == self.renderer.image.path.as_os_str(), "unexpected renderer link: {name}");
            let file = regular(&path)?;
            ensure!(link(&path)? == before, "{name} changed while being inspected");
            Ok((before, text, file))
        };
        let links = [read(NAMES[0])?, read(NAMES[1])?];
        // Recheck both after reading the links, not just before stepping into the directory.
        Ok(Seen { owner: directory(self.renderer.evidence)?, folder: directory(&self.dir)?, names, links })
    }

    fn check(&self, command: &Command, seen: Result<Seen>) -> Result<()> {
        let search = command.get_envs().find(|(k, _)| *k == "LD_LIBRARY_PATH").and_then(|(_, v)| v);
        ensure!(search == Some(self.search.as_os_str()), "renderer search path changed");
        let seen = seen.context("read the client's renderer aliases")?;
        ensure!(seen.owner == self.renderer.owner && seen.folder == self.folder, "renderer directory changed");
        ensure!(
            seen.names.len() == NAMES.len() && NAMES.iter().all(|name| seen.names.iter().any(|n| n == name)),
            "expected only the two renderer aliases"
        );
        for (i, (alias, text, file)) in seen.links.into_iter().enumerate() {
            ensure!(alias == self.links[i] && text == self.renderer.image.path.as_os_str(), "stale link: {}", NAMES[i]);
            ensure!(file == self.renderer.image.file, "renderer image changed: {}", NAMES[i]);
        }
        Ok(())
    }

    pub(super) fn verify(&self, command: &Command) -> Result<()> {
        self.check(command, self.observe())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn witness_stays_live_only_through_the_original_deadline_and_file_identities() {
        let dir = tempfile::tempdir().unwrap();
        let request = dir.path().join("request");
        let response = dir.path().join("response");
        let publish = |path: &Path, bytes: &[u8]| {
            let mut file = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
            file.write_all(bytes).unwrap();
            file.persist_noclobber(path).unwrap();
        };
        publish(&request, b"ask");
        publish(&response, b"confirm");
        let mut witness = Witness {
            sent: read_small(&request).unwrap(),
            received: read_small(&response).unwrap(),
            request,
            response,
            deadline: Instant::now() + Duration::from_secs(5),
        };
        witness.recheck().unwrap();
        witness.deadline = Instant::now();
        assert!(witness.recheck().unwrap_err().to_string().contains("late"));
        witness.deadline = Instant::now() + Duration::from_secs(5);
        let other = dir.path().join("other");
        publish(&other, b"confirm");
        fs::rename(other, &witness.response).unwrap();
        assert!(witness.recheck().unwrap_err().to_string().contains("changed"));
    }

    // Only synthetic facts. Never create a link, read a provider, or start an executable.
    fn sample() -> Renderer<'static> {
        let image = Image { path: "/runtime/libOSMesa.so.8".into(), file: Stamp(Identity(5, 7), 90, 20, 0) };
        Renderer { image, evidence: Path::new("/run"), owner: Identity(4, 1) }
    }

    fn aliases<'a>(renderer: &'a Renderer<'a>) -> Aliases<'a> {
        Aliases {
            renderer,
            dir: "/run/client0-gl".into(),
            folder: Identity(4, 2),
            links: [Stamp(Identity(4, 3), 23, 42, 0), Stamp(Identity(4, 4), 23, 42, 1)],
            search: "/run/client0-gl:/game:/game/natives:/game/jre64/lib".into(),
        }
    }

    fn snapshot() -> Seen {
        Seen {
            owner: Identity(4, 1),
            folder: Identity(4, 2),
            names: vec!["libOSMesa.so".into(), "libOSMesa.so.8".into()],
            links: [
                (Stamp(Identity(4, 3), 23, 42, 0), "/runtime/libOSMesa.so.8".into(), Stamp(Identity(5, 7), 90, 20, 0)),
                (Stamp(Identity(4, 4), 23, 42, 1), "/runtime/libOSMesa.so.8".into(), Stamp(Identity(5, 7), 90, 20, 0)),
            ],
        }
    }

    fn prepared() -> Command {
        let mut command = Command::new("not-run");
        command.env("LD_LIBRARY_PATH", "/run/client0-gl:/game:/game/natives:/game/jre64/lib");
        command
    }

    #[test]
    fn both_exact_links_in_either_directory_order_match_the_selected_image() {
        let renderer = sample();
        let aliases = aliases(&renderer);
        let mut seen = snapshot();
        seen.names.reverse();
        aliases.check(&prepared(), Ok(snapshot())).unwrap();
        aliases.check(&prepared(), Ok(seen)).unwrap();
    }

    #[test]
    fn replacing_either_link_or_changing_its_target_is_a_refusal() {
        let renderer = sample();
        let aliases = aliases(&renderer);
        for i in 0..2 {
            let reject = |seen| assert!(aliases.check(&prepared(), Ok(seen)).is_err());
            let mut state = snapshot();
            state.links[i].0 = Stamp(Identity(4, 9), 23, 42, 0);
            reject(state);
            let mut state = snapshot();
            state.links[i].1 = "/runtime/./libOSMesa.so.8".into(); // same resolved file, different link bytes
            reject(state);
            let mut state = snapshot();
            state.links[i].2 = Stamp(Identity(5, 8), 90, 20, 0);
            reject(state);
            let mut state = snapshot();
            state.links[i].2 = Stamp(Identity(5, 7), 90, 20, 1);
            reject(state);
        }
    }

    #[test]
    fn no_handoff_for_unknown_links_directory_drift_extra_entries_or_changed_search() {
        let renderer = sample();
        let aliases = aliases(&renderer);
        let command = prepared();
        assert!(aliases.check(&command, Err(std::io::Error::from(std::io::ErrorKind::NotFound).into())).is_err());
        assert!(aliases.check(prepared().env_remove("LD_LIBRARY_PATH"), Ok(snapshot())).is_err());
        assert!(aliases.check(prepared().env("LD_LIBRARY_PATH", "/run/client1-gl:/game"), Ok(snapshot())).is_err());
        let mut state = snapshot();
        state.names.pop();
        assert!(aliases.check(&command, Ok(state)).is_err());
        let mut state = snapshot();
        state.names.push("glibc-hwcaps".into());
        assert!(aliases.check(&command, Ok(state)).is_err());
        let mut state = snapshot();
        state.owner = Identity(4, 9);
        assert!(aliases.check(&command, Ok(state)).is_err());
        let mut state = snapshot();
        state.folder = Identity(4, 9);
        assert!(aliases.check(&command, Ok(state)).is_err());
    }
}
