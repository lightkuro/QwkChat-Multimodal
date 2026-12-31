//! Processes, from /proc.

use std::time::{Duration, Instant};

/// The parts of /proc/<pid>/stat that are used here.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stat {
    pub state: char,
    pub parent: u32,
    pub group: u32,
}

fn parse(text: &str) -> Option<Stat> {
    // the name is in brackets and can have anything in it, brackets included
    let mut f = text[text.rfind(')')? + 1..].split_ascii_whitespace();
    let state = f.next()?.chars().next()?;
    let (parent, group) = (f.next()?.parse().ok()?, f.next()?.parse().ok()?);
    Some(Stat { state, parent, group })
}

pub fn stat(pid: u32) -> Option<Stat> {
    parse(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
}

/// It runs (one that has ended, and that nobody has asked about yet, doesn't).
pub fn runs(pid: u32) -> bool {
    stat(pid).is_some_and(|s| !matches!(s.state, 'Z' | 'X'))
}

pub fn all() -> Vec<u32> {
    std::fs::read_dir("/proc").into_iter().flatten().flatten().filter_map(|e| e.file_name().to_str()?.parse().ok()).collect()
}

/// `pid`, what it started, and what that started, as well as the rest of its process group.
pub fn tree(pid: u32) -> Vec<u32> {
    let all: Vec<(u32, Stat)> = all().into_iter().filter_map(|p| Some((p, stat(p)?))).collect();
    let mut found = vec![pid];
    let mut i = 0;
    while i < found.len() {
        let of = found[i];
        for (p, s) in &all {
            if (s.parent == of || (i == 0 && s.group == pid)) && !found.contains(p) {
                found.push(*p);
            }
        }
        i += 1;
    }
    found.retain(|p| all.iter().any(|(q, s)| q == p && !matches!(s.state, 'Z' | 'X')) && *p > 1 && *p != std::process::id());
    found
}

fn signal(pid: u32, what: i32) {
    if pid > 1 && pid <= i32::MAX as u32 {
        unsafe { libc::kill(pid as i32, what) };
    }
}

/// One of ours that has ended stays listed until it's asked about.
fn collect(pid: u32) {
    unsafe { libc::waitpid(pid as i32, std::ptr::null_mut(), libc::WNOHANG) };
}

/// Wait until it has ended, at most this long. False: it's still there.
pub fn ended(pid: u32, within: Duration) -> bool {
    let until = Instant::now() + within;
    while runs(pid) {
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

/// End these: asked first, then by force.
fn end(pids: &[u32], patience: Duration) {
    pids.iter().for_each(|p| signal(*p, libc::SIGTERM));
    let until = Instant::now() + patience;
    let left: Vec<u32> = pids.iter().copied().filter(|p| !ended(*p, until.saturating_duration_since(Instant::now()))).collect();
    left.iter().for_each(|p| signal(*p, libc::SIGKILL));
    for p in pids {
        ended(*p, Duration::from_secs(10));
        collect(*p);
    }
}

/// End a process and everything it started.
pub fn end_tree(pid: u32) {
    end(&tree(pid), Duration::from_secs(3));
    // (what was started meanwhile)
    let late = tree(pid);
    if !late.is_empty() {
        end(&late, Duration::ZERO);
    }
    collect(pid);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn reads_a_stat_line_with_an_odd_name() {
        let s = parse("42 (a) b (c) S 7 42 42 0 -1 4194304 1 0 0 0 11 5 0 0 20 0 1 0 987654 1 2 3").unwrap();
        assert_eq!(s, Stat { state: 'S', parent: 7, group: 42 });
        assert!(runs(std::process::id()));
    }

    #[test]
    fn a_program_and_all_it_started_end_together() {
        use crate::linux::CommandExt;
        // the shell starts two more, one of which outlives its own parent
        let mut c = Command::new("sh").args(["-c", "(sleep 41 &) ; sleep 42 & wait"]).creation_flags(0).spawn().unwrap();
        std::thread::sleep(Duration::from_millis(300));
        let t = tree(c.id());
        assert_eq!(t.len(), 3, "{t:?}");
        end_tree(c.id());
        assert!(t.iter().all(|p| !runs(*p)));
        let _ = c.wait();
    }
}
