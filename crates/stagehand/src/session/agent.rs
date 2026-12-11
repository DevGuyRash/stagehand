//! stagehand's lab-only Java agent (`agent/README.md`), carried in the binary: the fixed tick, the game with no
//! display, and the lab's clock in the game's Lua. Loaded only into the lab's disposable games.

use anyhow::{Context, Result, bail};
use std::io::Write;
use std::path::{Path, PathBuf};

macro_rules! class {
    ($name:literal) => {
        (
            concat!("stagehand/agent/", $name, ".class"),
            include_bytes!(concat!("../../../../agent/classes/stagehand/agent/", $name, ".class")) as &[u8],
        )
    };
}

/// The agent's classes as `agent/classes` holds them (CI rebuilds them from `agent/src` and compares).
pub const CLASSES: &[(&str, &[u8])] = &[
    class!("Agent"),
    class!("Agent$1"),
    class!("Agent$2"),
    class!("Agent$3"),
    class!("Agent$Fitter"),
    class!("Agent$Site"),
    class!("Check"),
    class!("Clock"),
    class!("Dice"),
    class!("Dice$Epoch"),
    class!("Headless"),
    class!("Lockstep"),
    class!("Lockstep$Worker"),
    class!("LuaApi"),
    class!("LuaApi$Body"),
];

/// The main class that starts the game with no display.
pub const HEADLESS_MAIN: &str = "stagehand.agent.Headless";

/// The main class that fits the installed game's classes as a fixed-clock game would and verifies them, without
/// starting the game.
pub const CHECK_MAIN: &str = "stagehand.agent.Check";

/// The rates a fixed tick may be asked for, in game seconds per wall second (the agent holds the same bounds): slower
/// would leave the game a third of a second or more between frames, too slow to answer the lab.
pub const MIN_RATE: f64 = 0.05;
pub const MAX_RATE: f64 = 10_000.0;

/// The Java the agent's classes are built for (class file version 69): a game whose runtime is older cannot load them.
pub const JAVA: u32 = 25;

/// Whether the game's own runtime can load the agent: the `release` file beside the `java` the lab found (in its
/// runtime's folder), where it has one (a layout without one is left to the JVM to judge).
pub fn check_runtime(java: &Path) -> Result<()> {
    let Some(runtime) = java.parent().and_then(Path::parent) else { return Ok(()) };
    let Ok(text) = std::fs::read_to_string(runtime.join("release")) else { return Ok(()) };
    let version = text.lines().find_map(|l| l.strip_prefix("JAVA_VERSION=")).map(|v| v.trim_matches('"').to_string());
    let major = version.as_deref().and_then(|v| v.split('.').next()).and_then(|m| m.parse::<u32>().ok());
    match major {
        Some(m) if m < JAVA => bail!(
            "the game's Java is {}, older than the {JAVA} the lab's agent (single-player, no display, a fixed tick) needs",
            version.unwrap_or_default()
        ),
        _ => Ok(()),
    }
}

/// Write the agent's jar (its manifest names the agent's entry point).
pub fn write_jar(path: &Path) -> Result<()> {
    let mut zip =
        zip::ZipWriter::new(std::fs::File::create(path).with_context(|| format!("create {}", path.display()))?);
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .last_modified_time(zip::DateTime::default());
    zip.start_file("META-INF/MANIFEST.MF", options)?;
    zip.write_all(b"Manifest-Version: 1.0\r\nPremain-Class: stagehand.agent.Agent\r\n\r\n")?;
    for (name, bytes) in CLASSES {
        zip.start_file(*name, options)?;
        zip.write_all(bytes)?;
    }
    zip.finish()?;
    Ok(())
}

/// How the game's frames take their step of game time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Tick {
    /// The game's own way: each frame's step is the wall time it took (the stock game).
    Wall,
    /// Every frame one step of 1/60 s of game time, whatever it costs the machine, at `rate` game seconds per wall
    /// second (0: as fast as the machine allows).
    Fixed { rate: f64 },
}

impl Tick {
    /// `wall`, `max`, or a rate in game seconds per wall second (`1` is real time with every step the same size).
    pub fn parse(text: &str) -> Result<Tick> {
        match text.trim() {
            "wall" => Ok(Tick::Wall),
            "max" => Ok(Tick::Fixed { rate: 0.0 }),
            other => match other.strip_suffix('x').unwrap_or(other).parse::<f64>() {
                Ok(rate) if (MIN_RATE..=MAX_RATE).contains(&rate) => Ok(Tick::Fixed { rate }),
                _ => bail!(
                    "a tick is `wall`, `max`, or game seconds per wall second from {MIN_RATE} to {MAX_RATE} (1, 10, 50), \
                     not {other:?}"
                ),
            },
        }
    }

    /// The agent's options for this tick.
    pub fn agent_options(self) -> String {
        match self {
            Tick::Wall => "clock=wall".into(),
            Tick::Fixed { rate } => format!("clock=fixed,rate={rate}"),
        }
    }
}

impl std::fmt::Display for Tick {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Tick::Wall => f.write_str("wall"),
            Tick::Fixed { rate } if *rate == 0.0 => f.write_str("max"),
            Tick::Fixed { rate } => write!(f, "{rate}x"),
        }
    }
}

/// Whether a game's answer to the fixture's `tick` shows the tick asked for: its rate (`max`, or a number, compared as
/// one) and frames run on the fixed clock.
pub fn tick_took(asked: Tick, answer: &str) -> bool {
    let field = |name: &str| answer.split_whitespace().find_map(|w| w.strip_prefix(name));
    let Tick::Fixed { rate } = asked else { return false };
    // The fixture prints a rate as Lua's %g does (six significant digits), so it is compared as a number.
    let said = match field("rate=") {
        Some("max") => Some(0.0),
        Some(number) => number.parse::<f64>().ok(),
        None => None,
    };
    let same = said.is_some_and(|said| (said - rate).abs() <= 1e-5 * rate.max(1.0));
    same && field("frames=").and_then(|f| f.parse::<u64>().ok()).unwrap_or(0) > 0
}

/// The Steam Linux Runtimes' copies of the software OpenGL library (OSMesa), best first: the numbered runtimes
/// (`SteamLinuxRuntime_<N>`, the newest first, and in each its newest platform build), never the older codename ones
/// (soldier, sniper), which need libraries of their own beside them.
pub fn osmesa_candidates(libraries: &[PathBuf]) -> Vec<PathBuf> {
    fn dirs(dir: &Path) -> Vec<(String, PathBuf)> {
        std::fs::read_dir(dir)
            .map(|r| {
                r.flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_dir())
                    .filter_map(|p| Some((p.file_name()?.to_str()?.to_string(), p)))
                    .collect()
            })
            .unwrap_or_default()
    }
    // A version as numbers (`4.0.20261021.265997` -> [4, 0, 20261021, 265997]), so 4.0.10 comes after 4.0.2.
    fn numbers(text: &str) -> Vec<u64> {
        text.split(|c: char| !c.is_ascii_digit()).filter(|n| !n.is_empty()).filter_map(|n| n.parse().ok()).collect()
    }
    let mut found: Vec<(u64, Vec<u64>, PathBuf)> = Vec::new();
    for library in libraries {
        for (name, runtime) in dirs(&library.join("steamapps/common")) {
            let Some(number) = name.strip_prefix("SteamLinuxRuntime_").and_then(|n| n.parse::<u64>().ok()) else {
                continue;
            };
            for (platform, dir) in dirs(&runtime) {
                let Some((_, version)) = platform.split_once("_platform_") else { continue };
                let libs = dir.join("files/lib/x86_64-linux-gnu");
                let mut files: Vec<PathBuf> =
                    std::fs::read_dir(&libs).map(|r| r.flatten().map(|e| e.path()).collect()).unwrap_or_default();
                files.retain(|p| {
                    p.is_file()
                        && p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("libOSMesa.so.8"))
                });
                files.sort();
                if let Some(file) = files.into_iter().next() {
                    found.push((number, numbers(version), file));
                }
            }
        }
    }
    found.sort_by(|a, b| (b.0, &b.1).cmp(&(a.0, &a.1)));
    found.into_iter().map(|(_, _, file)| file).collect()
}

/// The software OpenGL library (OSMesa) GLFW's null platform will load: the system's, where its loader finds one that
/// loads, else the first of the Steam Linux Runtimes' that loads here (one built for a newer C library does not). Each
/// is tried by loading it, so a library this machine cannot load is never chosen; the error says what was tried.
#[cfg(target_os = "linux")]
pub fn find_osmesa(libraries: &[PathBuf]) -> std::result::Result<PathBuf, String> {
    let mut tried = Vec::new();
    match load(Path::new("libOSMesa.so.8")) {
        Ok(path) => return Ok(path),
        Err(e) => tried.push(format!("the system's libOSMesa.so.8: {e}")),
    }
    for candidate in osmesa_candidates(libraries) {
        match load(&candidate) {
            Ok(path) => return Ok(path),
            Err(e) => tried.push(format!("{}: {e}", candidate.display())),
        }
    }
    Err(tried.join("; "))
}

/// Load a shared library (a bare name through the system's loader) and say where it was found, then let it go.
#[cfg(target_os = "linux")]
fn load(library: &Path) -> std::result::Result<PathBuf, String> {
    use std::ffi::{CStr, CString};
    use std::os::unix::ffi::OsStrExt;
    let name = CString::new(library.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
    let error = || {
        // SAFETY: dlerror returns null or a C string valid until the next dl call on this thread.
        let e = unsafe { libc::dlerror() };
        if e.is_null() {
            "it did not load".to_string()
        } else {
            unsafe { CStr::from_ptr(e) }.to_string_lossy().into_owned()
        }
    };
    // SAFETY: a valid C string; the handle is closed below and nothing from the library is kept.
    let handle = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
    if handle.is_null() {
        return Err(error());
    }
    // Every function GLFW's null platform needs from it (its OSMesa context code; OSMesaCreateContextAttribs it takes
    // only where there is one), or it is not one GLFW can use.
    for function in [
        c"OSMesaCreateContextExt",
        c"OSMesaDestroyContext",
        c"OSMesaMakeCurrent",
        c"OSMesaGetColorBuffer",
        c"OSMesaGetDepthBuffer",
        c"OSMesaGetProcAddress",
    ] {
        // SAFETY: a live handle and a C string.
        if unsafe { libc::dlsym(handle, function.as_ptr()) }.is_null() {
            unsafe { libc::dlclose(handle) };
            return Err(format!("it has no {}, so GLFW cannot use it", function.to_string_lossy()));
        }
    }
    // Where it came from: the file of one of its own functions (found above).
    let symbol = unsafe { libc::dlsym(handle, c"OSMesaCreateContextExt".as_ptr()) };
    let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
    let path = if unsafe { libc::dladdr(symbol, &mut info) } != 0 && !info.dli_fname.is_null() {
        // Keep the loader's exact filename; replacing undecodable bytes could select a different file.
        let bytes = unsafe { CStr::from_ptr(info.dli_fname) }.to_bytes();
        Ok(PathBuf::from(std::ffi::OsStr::from_bytes(bytes)))
    } else {
        Err("its file could not be told".to_string())
    };
    unsafe { libc::dlclose(handle) };
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_embedded_classes_are_every_class_the_agent_builds() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../agent/classes/stagehand/agent");
        let mut on_disk: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| format!("stagehand/agent/{}", e.file_name().to_string_lossy()))
            .collect();
        on_disk.sort();
        let mut embedded: Vec<String> = CLASSES.iter().map(|(n, _)| n.to_string()).collect();
        embedded.sort();
        assert_eq!(embedded, on_disk);
        for (name, bytes) in CLASSES {
            // A class file: CAFEBABE, then version 69 (Java 25, the runtime the game ships).
            assert_eq!(&bytes[..4], &[0xCA, 0xFE, 0xBA, 0xBE], "{name}");
            assert_eq!(u16::from_be_bytes([bytes[6], bytes[7]]), 69, "{name}");
        }
    }

    #[test]
    fn the_jar_names_the_agent_and_holds_its_classes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent.jar");
        write_jar(&path).unwrap();
        let mut zip = zip::ZipArchive::new(std::fs::File::open(&path).unwrap()).unwrap();
        let mut manifest = String::new();
        std::io::Read::read_to_string(&mut zip.by_name("META-INF/MANIFEST.MF").unwrap(), &mut manifest).unwrap();
        assert!(manifest.contains("Premain-Class: stagehand.agent.Agent\r\n"), "{manifest}");
        for (name, bytes) in CLASSES {
            let mut read = Vec::new();
            std::io::Read::read_to_end(&mut zip.by_name(name).unwrap(), &mut read).unwrap();
            assert_eq!(&read, bytes, "{name}");
        }
    }

    #[test]
    fn a_tick_is_taken_only_when_the_game_says_the_rate_asked_and_frames_ran() {
        // The game's own answer in a live single-player session asked for `max`.
        let live = "rate=max step=0.016667 frames=32529 game_s=542.15 wall_s=456.77 achieved=1.19";
        assert!(tick_took(Tick::Fixed { rate: 0.0 }, live));
        assert!(!tick_took(Tick::Fixed { rate: 1.0 }, live));
        assert!(tick_took(Tick::Fixed { rate: 50.0 }, "rate=50 step=0.016667 frames=3 game_s=0.05"));
        assert!(tick_took(Tick::Fixed { rate: 0.5 }, "rate=0.5 frames=1"));
        // Lua's %g keeps six significant digits.
        assert!(tick_took(Tick::Fixed { rate: 1.234567 }, "rate=1.23457 frames=9"));
        assert!(!tick_took(Tick::Fixed { rate: 1.3 }, "rate=1.23457 frames=9"));
        assert!(!tick_took(Tick::Fixed { rate: 0.05 }, "rate=max frames=9"));
        assert!(!tick_took(Tick::Fixed { rate: 0.0 }, "rate=max step=0.016667 frames=0 game_s=0.00"));
        assert!(!tick_took(Tick::Wall, live));
    }

    #[test]
    fn a_game_on_an_older_java_is_refused_before_it_starts() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("jre64/bin")).unwrap();
        let java = dir.path().join("jre64/bin/java");
        // No release file: the JVM judges.
        assert!(check_runtime(&java).is_ok());
        for (release, ok) in
            [("JAVA_VERSION=\"25.0.5\"", true), ("JAVA_VERSION=\"27\"", true), ("JAVA_VERSION=\"17.0.9\"", false)]
        {
            std::fs::write(dir.path().join("jre64/release"), format!("IMPLEMENTOR=\"x\"\n{release}\n")).unwrap();
            assert_eq!(check_runtime(&java).is_ok(), ok, "{release}");
        }
    }

    #[test]
    fn ticks_read_as_written_and_refuse_what_is_not_a_speed() {
        assert_eq!(Tick::parse("wall").unwrap(), Tick::Wall);
        assert_eq!(Tick::parse("max").unwrap(), Tick::Fixed { rate: 0.0 });
        assert_eq!(Tick::parse("1").unwrap(), Tick::Fixed { rate: 1.0 });
        assert_eq!(Tick::parse("50x").unwrap(), Tick::Fixed { rate: 50.0 });
        for bad in ["0", "-3", "fast", "inf", "NaN", ""] {
            assert!(Tick::parse(bad).is_err(), "{bad}");
        }
        assert_eq!(Tick::Fixed { rate: 0.0 }.to_string(), "max");
        assert_eq!(Tick::Fixed { rate: 50.0 }.to_string(), "50x");
        assert_eq!(Tick::Fixed { rate: 0.0 }.agent_options(), "clock=fixed,rate=0");
        // The bounds the agent holds too: a frame at least every third of a second, and no rate past 10000.
        assert_eq!(Tick::parse("0.05").unwrap(), Tick::Fixed { rate: 0.05 });
        assert_eq!(Tick::parse("10000").unwrap(), Tick::Fixed { rate: 10_000.0 });
        for bad in ["0.04", "10001", "0.0001"] {
            assert!(Tick::parse(bad).is_err(), "{bad}");
        }
        assert_eq!(Tick::Wall.agent_options(), "clock=wall");
    }

    #[test]
    fn osmesa_candidates_are_the_numbered_runtimes_newest_first() {
        let root = tempfile::tempdir().unwrap();
        let library = root.path().join("lib1");
        let put = |runtime: &str, platform: &str| {
            let p = library
                .join("steamapps/common")
                .join(runtime)
                .join(platform)
                .join("files/lib/x86_64-linux-gnu/libOSMesa.so.8.0.0");
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, b"").unwrap();
            p
        };
        // The names this machine's Steam library has, and a version that sorts wrongly as text (4.0.10 after 4.0.2).
        put("SteamLinuxRuntime_soldier", "soldier_platform_0.20250101.1");
        put("SteamLinuxRuntime_sniper", "sniper_platform_3.0.20250101.1");
        let old = put("SteamLinuxRuntime_3", "sniper_platform_3.0.1");
        let four_2 = put("SteamLinuxRuntime_4", "steamrt4_platform_4.0.2");
        let four_10 = put("SteamLinuxRuntime_4", "steamrt4_platform_4.0.10");
        std::fs::create_dir_all(library.join("steamapps/common/SteamLinuxRuntime")).unwrap();
        assert_eq!(osmesa_candidates(&[library]), vec![four_10, four_2, old]);
        assert!(osmesa_candidates(&[root.path().join("none")]).is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_library_that_is_not_osmesa_or_does_not_load_is_never_chosen() {
        let root = tempfile::tempdir().unwrap();
        let fake = root.path().join("libOSMesa.so.8");
        std::fs::write(&fake, b"not a library").unwrap();
        assert!(load(&fake).is_err());
        // The C library loads, but it is not OSMesa.
        assert!(load(Path::new("libc.so.6")).unwrap_err().contains("no OSMesaCreateContextExt"));
    }
}
