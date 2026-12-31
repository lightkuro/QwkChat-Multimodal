//! QwkChat on Linux. Everything that's particular to Linux is in this folder; the rest of `src` is shared with Windows.
//!
//! `main.rs` takes `audio.rs`, `video.rs` and `platform.rs` from here instead of the Windows ones: they have the same
//! functions. The other files of this folder are used from `#[cfg(unix)]` lines in the shared files.

pub mod desktop;
pub mod keyring;
pub mod memory;
pub mod proc;
pub mod sound;

use std::path::PathBuf;

/// The file permissions and crash dump size this app was started with, which [`begin`] tightens for the app itself. The
/// programs it starts get these back: a browser's downloads are none of its business.
static GIVEN: std::sync::OnceLock<(libc::mode_t, libc::rlim_t)> = std::sync::OnceLock::new();

/// Windows' `creation_flags`, so that the shared code can start programs the same way. What's started gets a process group
/// of its own, so it can be ended as a whole, and the permissions this app was given.
pub trait CommandExt {
    fn creation_flags(&mut self, flags: u32) -> &mut Self;
}

impl CommandExt for std::process::Command {
    fn creation_flags(&mut self, _flags: u32) -> &mut Self {
        use std::os::unix::process::CommandExt;
        if let Some(&(mask, core)) = GIVEN.get() {
            // SAFETY: only calls that are allowed between fork and exec
            unsafe {
                self.pre_exec(move || {
                    libc::umask(mask);
                    set_core(core);
                    Ok(())
                });
            }
        }
        self.process_group(0)
    }
}

pub fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

/// An XDG folder: relative ones don't count, as the specification says.
fn xdg(var: &str, usual: &str) -> PathBuf {
    std::env::var_os(var).map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home().join(usual))
}

/// ~/.local/share
pub fn data_home() -> PathBuf {
    xdg("XDG_DATA_HOME", ".local/share")
}

/// ~/.config
pub fn config_home() -> PathBuf {
    xdg("XDG_CONFIG_HOME", ".config")
}

/// For locks and sockets: a folder only this user can get into.
pub fn runtime() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|p| p.is_absolute() && p.is_dir()) {
        Some(d) => d,
        None => {
            let d = crate::settings::app_dir().join("run");
            let _ = std::fs::create_dir_all(&d);
            let _ = std::fs::set_permissions(&d, std::os::unix::fs::PermissionsExt::from_mode(0o700));
            d
        }
    }
}

pub fn on_path(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?).map(|d| d.join(name)).find(|p| p.is_file())
}

/// Start one of our own programs. What's inside an AppImage is only there while that copy of it runs, so there it's started
/// through the AppImage's file, as a copy of its own (QwkTray's linux/AppRun knows the names).
pub fn start_program(exe: &std::path::Path, args: &[&str]) -> std::io::Result<()> {
    let place = |k: &str| std::env::var_os(k).map(PathBuf::from);
    let mut c = match (place("APPIMAGE"), place("APPDIR"), exe.file_name()) {
        (Some(image), Some(dir), Some(name)) if exe.starts_with(&dir) && image.is_file() => {
            let mut c = std::process::Command::new(image);
            c.arg(name);
            c
        }
        _ => std::process::Command::new(exe),
    };
    let mut child = c.args(args).stdin(std::process::Stdio::null()).creation_flags(0).spawn()?;
    // (one that has ended stays listed until it's asked about)
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// How large a crash dump may get, up to what the system allows.
fn set_core(size: libc::rlim_t) -> libc::rlim_t {
    unsafe {
        let mut l: libc::rlimit = std::mem::zeroed();
        if libc::getrlimit(libc::RLIMIT_CORE, &mut l) != 0 {
            return 0;
        }
        let was = l.rlim_cur;
        l.rlim_cur = size.min(l.rlim_max);
        libc::setrlimit(libc::RLIMIT_CORE, &l);
        was
    }
}

/// What this app was started with to show that the user asked for it: with it, the desktop lets the first window come to the
/// front. It works once.
static ASKED_FOR: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

pub fn asked_for() -> Option<String> {
    ASKED_FOR.lock().unwrap_or_else(|e| e.into_inner()).take()
}

/// At the very start: files this app makes are for this user only, and a crash leaves no copy of the memory on the disk.
pub fn begin() {
    let on_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|d| !d.is_empty());
    let (wayland, x11) = (std::env::var("XDG_ACTIVATION_TOKEN").ok(), std::env::var("DESKTOP_STARTUP_ID").ok());
    *ASKED_FOR.lock().unwrap_or_else(|e| e.into_inner()) = if on_wayland { wayland.or(x11) } else { x11 }.filter(|t| !t.is_empty());
    // SAFETY: nothing else runs yet. (The programs started from here must not take it for theirs)
    unsafe {
        std::env::remove_var("XDG_ACTIVATION_TOKEN");
        std::env::remove_var("DESKTOP_STARTUP_ID");
    }
    // (1 and not 0: where crashes go to a reporting program, as on Ubuntu and Fedora, Linux ignores every limit but this one)
    GIVEN.get_or_init(|| (unsafe { libc::umask(0o077) }, set_core(1)));
}

/// A file the user saved somewhere is an ordinary one of theirs, not one of this app's.
pub fn ordinary(path: &std::path::Path) {
    let mask = GIVEN.get().map_or(0o022, |g| g.0);
    let _ = std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o666 & !mask));
}

/// A lock on a file in [`runtime`], held until it's dropped (or the process ends).
pub struct Lock(#[allow(dead_code)] std::fs::File);

/// None: another process has it for longer than `wait`.
pub fn lock(name: &str, wait: std::time::Duration) -> Option<Lock> {
    use std::os::fd::AsRawFd;
    let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(runtime().join(name)).ok()?;
    let until = std::time::Instant::now() + wait;
    while unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        if std::time::Instant::now() >= until {
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    Some(Lock(f))
}

/// This PC's time zone, in minutes from UTC.
pub fn utc_offset() -> i64 {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) as libc::time_t;
    let mut t: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&now, &mut t) };
    t.tm_gmtoff as i64 / 60
}

/// The graphics card's memory in GB (the card with the most wins; 0: unknown).
pub fn gpu_gb() -> f64 {
    let gib = (1u64 << 30) as f64;
    let kernel = std::fs::read_dir("/sys/class/drm")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| std::fs::read_to_string(e.path().join("device/mem_info_vram_total")).ok()?.trim().parse::<f64>().ok())
        .fold(0.0, f64::max);
    // (NVIDIA's driver has its own way to be asked)
    let nvidia = std::process::Command::new("nvidia-smi").args(["--query-gpu=memory.total", "--format=csv,noheader,nounits"]).stdin(std::process::Stdio::null()).output().ok();
    let nvidia = nvidia.map(|o| String::from_utf8_lossy(&o.stdout).lines().filter_map(|l| l.trim().parse::<f64>().ok()).fold(0.0, f64::max)).unwrap_or(0.0);
    (kernel / gib).max(nvidia / 1024.0)
}

/// Families this computer has fonts of, from fontconfig.
pub fn font_families() -> Vec<String> {
    let out = std::process::Command::new("fc-list").args([":", "family"]).stdin(std::process::Stdio::null()).output();
    let text = out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    let mut v: Vec<String> = text.lines().flat_map(|l| l.split(',')).map(|f| f.trim().to_string()).filter(|f| !f.is_empty()).collect();
    v.sort();
    v.dedup();
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The app's own files are private, but not those of the programs it starts, nor what the user saves.
    #[test]
    fn programs_get_the_usual_permissions_back() {
        // (in a process of its own: these count for all of it, and other tests run beside this one)
        if std::env::var_os("QWKCHAT_TEST_MASK").is_none() {
            let me = std::env::current_exe().unwrap();
            let o = std::process::Command::new("sh").args(["-c", "umask 022; exec \"$0\" --exact linux::tests::programs_get_the_usual_permissions_back"]).arg(me).env("QWKCHAT_TEST_MASK", "1").output().unwrap();
            return assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stdout));
        }
        use std::os::unix::fs::PermissionsExt;
        let limit = || unsafe {
            let mut l: libc::rlimit = std::mem::zeroed();
            libc::getrlimit(libc::RLIMIT_CORE, &mut l);
            l
        };
        let before = limit();
        begin();
        assert_eq!((limit().rlim_cur, limit().rlim_max), (before.rlim_max.min(1), before.rlim_max));
        let o = std::process::Command::new("sh").args(["-c", "umask; ulimit -c"]).creation_flags(0).output().unwrap();
        let core = if before.rlim_cur == libc::RLIM_INFINITY { "unlimited".to_string() } else { (before.rlim_cur / 512).to_string() };
        assert_eq!(String::from_utf8_lossy(&o.stdout).split_whitespace().collect::<Vec<_>>(), ["0022", core.as_str()]);
        let p = std::env::temp_dir().join(format!("qwkchat-mask-{}", std::process::id()));
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        std::fs::write(&p, "x").unwrap();
        assert_eq!(mode(&p), 0o600);
        ordinary(&p);
        assert_eq!(mode(&p), 0o644);
        let _ = std::fs::remove_file(&p);
    }
}
