//! How git runs as a subprocess: never waiting on a person (no terminal
//! prompt, no stdin) and never for ever (killed after [`LIMIT`]). A hung
//! remote, a credential prompt or a hook that reads stdin would otherwise
//! hold the blocking thread and the command run that started it.

use std::io::Read;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// The longest one git call may take: past a big fetch or a slow commit
/// hook, short of for ever.
pub(crate) const LIMIT: Duration = Duration::from_secs(15 * 60);

/// `git`, set up to run without a person.
pub(crate) fn git() -> Command {
    let mut cmd = Command::new("git");
    cmd.stdin(Stdio::null())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never");
    cmd
}

/// [`Command::output`], killed after `limit`.
pub(crate) trait Bounded {
    fn bounded_output(&mut self) -> std::io::Result<Output> {
        self.output_within(LIMIT)
    }
    fn output_within(&mut self, limit: Duration) -> std::io::Result<Output>;
}

impl Bounded for Command {
    fn output_within(&mut self, limit: Duration) -> std::io::Result<Output> {
        let mut child = self.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        let drain = |pipe: Option<Box<dyn Read + Send>>| {
            std::thread::spawn(move || {
                let mut bytes = Vec::new();
                if let Some(mut pipe) = pipe {
                    let _ = pipe.read_to_end(&mut bytes);
                }
                bytes
            })
        };
        let out = drain(
            child
                .stdout
                .take()
                .map(|p| Box::new(p) as Box<dyn Read + Send>),
        );
        let err = drain(
            child
                .stderr
                .take()
                .map(|p| Box::new(p) as Box<dyn Read + Send>),
        );
        let deadline = Instant::now() + limit;
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    format!("git took longer than {} s and was stopped", limit.as_secs()),
                ));
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        Ok(Output {
            status,
            stdout: out.join().unwrap_or_default(),
            stderr: err.join().unwrap_or_default(),
        })
    }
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
}
