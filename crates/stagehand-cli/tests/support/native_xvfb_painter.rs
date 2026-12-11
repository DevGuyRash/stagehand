//! Test-only X11 client for a Stagehand-owned, disposable Xvfb. Build only in the native CI job.
use std::env;
use std::ffi::{CStr, c_char, c_int, c_ulong, c_ushort, c_void};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::ptr;
use std::time::Duration;

#[repr(C)]
#[derive(Default)]
struct XColor {
    pixel: c_ulong,
    red: c_ushort,
    green: c_ushort,
    blue: c_ushort,
    flags: c_char,
    pad: c_char,
}

#[link(name = "X11")]
unsafe extern "C" {
    fn XOpenDisplay(name: *const c_char) -> *mut c_void;
    fn XCloseDisplay(display: *mut c_void) -> c_int;
    fn XDefaultScreen(display: *mut c_void) -> c_int;
    fn XRootWindow(display: *mut c_void, screen: c_int) -> c_ulong;
    fn XDefaultColormap(display: *mut c_void, screen: c_int) -> c_ulong;
    fn XAllocNamedColor(
        display: *mut c_void,
        map: c_ulong,
        name: *const c_char,
        screen_color: *mut XColor,
        exact_color: *mut XColor,
    ) -> c_int;
    fn XSetWindowBackground(display: *mut c_void, window: c_ulong, pixel: c_ulong) -> c_int;
    fn XClearWindow(display: *mut c_void, window: c_ulong) -> c_int;
    fn XSync(display: *mut c_void, discard: c_int) -> c_int;
}

fn owned_display(evidence: &Path) -> (String, PathBuf, u32) {
    let root = PathBuf::from(env::var_os("STAGEHAND_NATIVE_XVFB_ROOT").expect("native test root"));
    assert_eq!(evidence, root.join("evidence"), "not the native test's own evidence");
    let display = env::var("DISPLAY").expect("Stagehand provided DISPLAY");
    let number: u32 = display.strip_prefix(':').expect("local display").parse().expect("numeric display");
    assert_eq!(display, format!(":{number}"));
    let marker = format!("\"display\":\"{display}\"");
    let contents = fs::read_to_string(evidence.join("events.jsonl")).expect("owned session event log");
    let event = contents
        .lines()
        .find(|row| {
            row.contains("\"kind\":\"spawn\"") && row.contains("\"what\":\"display0\"") && row.contains(&marker)
        })
        .expect("Stagehand spawned display0 with this exact display number");
    let (_, pid_text) = event.split_once("\"pid\":").expect("recorded Xvfb pid");
    let pid: u32 =
        pid_text.trim_start().split(|c: char| !c.is_ascii_digit()).next().unwrap().parse().expect("numeric Xvfb pid");
    assert_eq!(
        fs::read_link(format!("/proc/{pid}/exe")).unwrap().canonicalize().unwrap(),
        Path::new("/usr/bin/Xvfb").canonicalize().unwrap(),
        "only the real, Stagehand-spawned Xvfb is eligible"
    );
    let argv = fs::read(format!("/proc/{pid}/cmdline")).unwrap();
    let args: Vec<_> = argv.split(|&b| b == 0).map(|s| std::str::from_utf8(s).unwrap()).collect();
    let option = |key: &str| {
        let index = args.iter().position(|&word| word == key).expect("owned Xvfb launch option");
        args[index + 1]
    };
    assert!(option("-displayfd").parse::<u32>().is_ok(), "Xvfb selected the display itself");
    assert_eq!(option("-nolisten"), "tcp");
    let lease = PathBuf::from(option("-fbdir")).canonicalize().expect("owned framebuffer directory");
    assert_eq!(lease.parent(), Some(root.join("leases").as_path()));
    assert_eq!(fs::metadata(&lease).unwrap().permissions().mode() & 0o077, 0);
    let server_auth = Path::new(option("-auth"));
    assert_eq!(server_auth.parent(), Some(lease.as_path()));
    assert_eq!(fs::symlink_metadata(server_auth).unwrap().permissions().mode() & 0o777, 0o600);
    (display, lease, pid)
}

fn main() {
    let args: Vec<_> = env::args().skip(1).collect();
    let probe = args.first().is_some_and(|arg| arg == "--probe");
    let cache = if probe {
        PathBuf::from(args.get(2).expect("owned evidence argument")).join("client0-cache")
    } else {
        PathBuf::from(args.iter().find_map(|arg| arg.strip_prefix("-cachedir=")).expect("synthetic Java launch cache"))
    };
    let evidence = cache.parent().unwrap();
    let (display, lease, pid) = owned_display(evidence);
    let denied = probe && args.get(1).is_some_and(|value| value == "denied");
    let authority = PathBuf::from(env::var_os("XAUTHORITY").expect("an explicit authority path"));
    if denied {
        assert_eq!(authority, evidence.parent().unwrap().join("empty-xauthority"));
        let metadata = fs::symlink_metadata(&authority).unwrap();
        assert!(metadata.is_file() && metadata.len() == 0, "the negative test must present no cookie");
    } else {
        assert_eq!(authority.parent(), Some(lease.as_path()));
        let metadata = fs::symlink_metadata(&authority).unwrap();
        assert!(metadata.is_file() && metadata.len() > 0);
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
        assert_eq!(env::var("XDG_SESSION_TYPE").as_deref(), Ok("x11"));
        assert!(env::var_os("WAYLAND_DISPLAY").is_none() && env::var_os("WAYLAND_SOCKET").is_none());
        assert!(env::var_os("XAUTHLOCALHOSTNAME").is_none());
        let runtime = PathBuf::from(env::var_os("XDG_RUNTIME_DIR").expect("private runtime"));
        assert_eq!(runtime.parent(), Some(lease.as_path()));
    }
    // SAFETY: The environment has been checked against this test's live Stagehand-spawned Xvfb.
    let handle = unsafe { XOpenDisplay(ptr::null()) };
    if denied {
        if !handle.is_null() {
            // SAFETY: This handle came from XOpenDisplay and is still live.
            unsafe { XCloseDisplay(handle) };
            panic!("the owned Xvfb accepted an X client with no authorization");
        }
        println!("private X authorization denied");
        return;
    }
    assert!(!handle.is_null(), "could not authenticate to the owned Xvfb");
    if probe {
        assert_eq!(args[1], "authorized");
        // SAFETY: This handle came from XOpenDisplay and is still live.
        unsafe { XCloseDisplay(handle) };
        println!("private X authorization accepted");
        return;
    }
    let color: &CStr = c"#376da9";
    // SAFETY: The connection is open; all Xlib objects are from its root and default colormap.
    unsafe {
        let screen = XDefaultScreen(handle);
        let root = XRootWindow(handle, screen);
        let map = XDefaultColormap(handle, screen);
        let (mut actual, mut exact) = (XColor::default(), XColor::default());
        assert_ne!(XAllocNamedColor(handle, map, color.as_ptr(), &mut actual, &mut exact), 0);
        XSetWindowBackground(handle, root, actual.pixel);
        XClearWindow(handle, root);
        XSync(handle, 0);
    }
    fs::write(cache.join("native-xvfb.proof"), format!("{display}\n{}\n{pid}\n", authority.display())).unwrap();
    fs::write(cache.join("console.txt"), "[STAGEHAND] READY synthetic Xvfb color\n").unwrap();
    // Retain the X connection so Xvfb cannot reset the color when its last client disconnects.
    loop {
        std::thread::sleep(Duration::from_secs(1));
    }
}
