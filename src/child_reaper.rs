//! Child-process reaper: a global registry of every child PID the caller
//! has tracked, so everything spawned dies with the parent (SIGTERM first,
//! matching the process-group cleanup contract of the orchestrator binary).
//!
//! Extracted from `gnostr-pool-orchestrator`; generic enough for any
//! long-running process that spawns children it must outlive.

use std::process::Child;
use std::sync::{Mutex, OnceLock};

/// SIGTERM every PID in `children`.
pub fn kill_all(children: &[u32]) {
    for pid in children {
        unsafe {
            libc::kill(*pid as i32, libc::SIGTERM);
        }
    }
}

/// Global list of child PIDs (tracked processes are killed at exit).
fn registry() -> &'static Mutex<Vec<u32>> {
    static REGISTRY: OnceLock<Mutex<Vec<u32>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(Vec::new()))
}

/// Register a child for cleanup at exit; returns its PID.
pub fn track(child: &Child) -> u32 {
    let pid = child.id();
    registry().lock().unwrap().push(pid);
    pid
}

/// True while `pid` names a live process (`kill(pid, 0)` succeeded).
pub fn pid_alive(pid: u32) -> bool {
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

/// Snapshot of every tracked PID (for `kill_all` at shutdown).
pub fn tracked() -> Vec<u32> {
    registry().lock().unwrap().clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn track_registers_and_snapshot_lists() {
        let mut child = Command::new("sleep").arg("30").spawn().unwrap();
        let pid = track(&child);
        assert!(tracked().contains(&pid));
        assert!(pid_alive(pid));
        let _ = child.kill();
        let _ = child.wait();
    }
}
