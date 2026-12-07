//! How git runs as a subprocess: never waiting on a person (no terminal
//! prompt, no stdin) and never for ever (killed after [`LIMIT`]). A hung
//! remote, a credential prompt or a hook that reads stdin would otherwise
//! hold the blocking thread and the command run that started it.

use std::io::Read;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// The longest one git call may take: past a big fetch or a slow commit
/// hook, short of for ever.
pub const LIMIT: Duration = Duration::from_secs(15 * 60);

/// `git`, set up to run without a person. A path it is given is a path:
/// `GIT_LITERAL_PATHSPECS` stops `[id].tsx` or `*` being read as a pattern
/// that names other files.
pub fn git() -> Command {
    let mut cmd = Command::new("git");
    cmd.stdin(Stdio::null())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        .env("GIT_LITERAL_PATHSPECS", "1");
    cmd
}

/// [`Command::output`], killed after `limit`.
pub trait Bounded {
    fn bounded_output(&mut self) -> std::io::Result<Output> {
        self.output_within(LIMIT)
    }
    fn output_within(&mut self, limit: Duration) -> std::io::Result<Output>;
}

/// After git exits, how long its output pipes get to close. A hook or a
/// credential helper that left a background child holding them would
/// otherwise hold the call too; what was read by then is the output.
const DRAIN_GRACE: Duration = Duration::from_secs(2);

impl Bounded for Command {
    fn output_within(&mut self, limit: Duration) -> std::io::Result<Output> {
        use std::sync::{mpsc, Arc, Mutex};
        // Its own process group, so a timeout stops what git started too
        // (a hook, ssh), not only git.
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(self, 0);
        let mut child = self.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        let pid = child.id();
        // Each pipe fills a buffer as it reads, so what arrived is there
        // when a child outlives git and keeps the pipe open.
        let drain = |pipe: Option<Box<dyn Read + Send>>| {
            let bytes = Arc::new(Mutex::new(Vec::new()));
            let (done_tx, done_rx) = mpsc::channel::<()>();
            let held = bytes.clone();
            std::thread::spawn(move || {
                if let Some(mut pipe) = pipe {
                    let mut chunk = [0u8; 8192];
                    while let Ok(n) = pipe.read(&mut chunk) {
                        if n == 0 {
                            break;
                        }
                        held.lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .extend(&chunk[..n]);
                    }
                }
                let _ = done_tx.send(());
            });
            (bytes, done_rx)
        };
        let (out, out_done) = drain(
            child
                .stdout
                .take()
                .map(|p| Box::new(p) as Box<dyn Read + Send>),
        );
        let (err, err_done) = drain(
            child
                .stderr
                .take()
                .map(|p| Box::new(p) as Box<dyn Read + Send>),
        );
        // Waiting is a thread's, so the answer comes the moment git exits.
        let (status_tx, status_rx) = mpsc::channel();
        let waiter = std::thread::spawn(move || {
            let status = child.wait();
            let _ = status_tx.send(status);
            child
        });
        let deadline = Instant::now() + limit;
        let status = match status_rx.recv_timeout(limit) {
            Ok(status) => status?,
            Err(_) => {
                kill_group(pid);
                let _ = waiter.join();
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    format!("git took longer than {} s and was stopped", limit.as_secs()),
                ));
            }
        };
        let _ = waiter.join();
        let until = (Instant::now() + DRAIN_GRACE).min(deadline.max(Instant::now()));
        for done in [&out_done, &err_done] {
            let _ = done.recv_timeout(until.saturating_duration_since(Instant::now()));
        }
        let take = |bytes: &Arc<Mutex<Vec<u8>>>| {
            std::mem::take(&mut *bytes.lock().unwrap_or_else(|e| e.into_inner()))
        };
        Ok(Output {
            status,
            stdout: take(&out),
            stderr: take(&err),
        })
    }
}

/// Stop `pid` and everything it started (its process group).
fn kill_group(pid: u32) {
    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .args(["-KILL", "--", &format!("-{pid}")])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(not(unix))]
    let _ = pid;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_past_its_limit_is_stopped() {
        let started = Instant::now();
        let err = Command::new("sleep")
            .arg("5")
            .output_within(Duration::from_millis(200))
            .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn git_reads_no_stdin_and_asks_no_one() {
        let cmd = git();
        let prompt = cmd
            .get_envs()
            .find(|(k, _)| *k == "GIT_TERMINAL_PROMPT")
            .and_then(|(_, v)| v);
        assert_eq!(prompt, Some(std::ffi::OsStr::new("0")));
        let echoed = git()
            .args(["hash-object", "--stdin"])
            .bounded_output()
            .unwrap();
        // Stdin is empty, not the test's: the hash of no bytes.
        assert_eq!(
            String::from_utf8_lossy(&echoed.stdout).trim(),
            "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391"
        );
    }

    /// A child git left running, holding its pipes, doesn't hold the call.
    #[test]
    fn a_child_holding_the_pipes_does_not_hold_the_call() {
        let started = Instant::now();
        let out = Command::new("sh")
            .args(["-c", "sleep 8 & echo hi"])
            .output_within(Duration::from_secs(30))
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "hi");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
    }

    /// A timeout stops what git started, not only git.
    #[cfg(unix)]
    #[test]
    fn a_timeout_stops_the_process_group() {
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("pid");
        let script = format!("sleep 30 & echo $! > {}; wait", pidfile.display());
        Command::new("sh")
            .args(["-c", &script])
            .output_within(Duration::from_millis(500))
            .unwrap_err();
        let pid = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .to_string();
        let alive = || {
            Command::new("kill")
                .args(["-0", &pid])
                .stderr(Stdio::null())
                .status()
                .unwrap()
                .success()
        };
        let until = Instant::now() + Duration::from_secs(3);
        while alive() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!alive(), "the child of the stopped call still runs");
    }

    /// A call that is quick takes no longer than it is.
    #[test]
    fn a_quick_call_waits_for_nothing() {
        let started = Instant::now();
        for _ in 0..25 {
            Command::new("true")
                .output_within(Duration::from_secs(5))
                .unwrap();
        }
        assert!(
            started.elapsed() < Duration::from_millis(250),
            "{:?}",
            started.elapsed()
        );
    }
}
