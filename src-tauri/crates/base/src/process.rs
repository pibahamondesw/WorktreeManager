use std::io::{self, Read, Write};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::platform;

const OUTPUT_TAIL: usize = 4 * 1024;

/// The end of a failed command's output, kept as the cause.
pub fn tail(output: &str) -> &str {
    let mut start = output.len().saturating_sub(OUTPUT_TAIL);
    while !output.is_char_boundary(start) {
        start += 1;
    }
    &output[start..]
}

/// Starts a fire-and-forget command and waits for it on its own thread so it leaves no zombie.
pub fn spawn_and_reap(command: &mut Command) -> io::Result<JoinHandle<io::Result<ExitStatus>>> {
    let mut child = command.spawn()?;
    Ok(std::thread::spawn(move || child.wait()))
}

/// Feeds `input` to the command and captures what it prints. Past `timeout` its whole process
/// group is stopped and the error is [`io::ErrorKind::TimedOut`], even if a process outside it,
/// such as a shared SSH connection, still holds the output open.
pub fn output_within(command: &mut Command, input: &[u8], timeout: Duration) -> io::Result<Output> {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut process = OwnedProcess::try_spawn(command)?;
    let stdout = read_all(process.child.stdout.take().unwrap());
    let stderr = read_all(process.child.stderr.take().unwrap());
    let mut stdin = process.child.stdin.take().unwrap();
    let payload = input.to_vec();
    let writer = std::thread::spawn(move || stdin.write_all(&payload));
    let deadline = Instant::now() + timeout;
    let exit = loop {
        match process.child.try_wait()? {
            Some(status) => break Ok(status),
            None if Instant::now() >= deadline => break Err(io::ErrorKind::TimedOut),
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    process.terminate();
    let status = exit?;
    let _ = writer.join();
    let (stdout, stderr) = (stdout.join().unwrap(), stderr.join().unwrap());
    Ok(Output {
        status,
        stdout: stdout?,
        stderr: stderr.unwrap_or_default(),
    })
}

fn read_all(mut stream: impl Read + Send + 'static) -> JoinHandle<io::Result<Vec<u8>>> {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stream.read_to_end(&mut bytes).map(|_| bytes)
    })
}

pub struct OwnedProcess {
    child: Child,
    terminated: bool,
}

impl OwnedProcess {
    pub fn spawn(command: &mut Command) -> Result<Self, String> {
        Self::try_spawn(command).map_err(|error| error.to_string())
    }

    pub fn try_spawn(command: &mut Command) -> io::Result<Self> {
        Ok(Self {
            child: platform::own_group(command).spawn()?,
            terminated: false,
        })
    }

    pub fn id(&self) -> u32 {
        self.child.id()
    }

    pub fn child_mut(&mut self) -> &mut Child {
        &mut self.child
    }

    pub fn poll(&mut self) -> Result<Option<Option<i32>>, String> {
        self.child
            .try_wait()
            .map(|status| status.map(|status| status.code()))
            .map_err(|error| error.to_string())
    }

    pub fn terminate(&mut self) {
        if self.terminated {
            return;
        }
        self.terminated = true;
        let group = self.child.id();
        if !platform::tree_alive(group) {
            let _ = self.child.wait();
            return;
        }
        let _ = platform::signal_tree(group, false);
        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline {
            let _ = self.child.try_wait();
            if !platform::tree_alive(group) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = platform::signal_tree(group, true);
        let _ = self.child.wait();
    }
}

impl Drop for OwnedProcess {
    fn drop(&mut self) {
        self.terminate();
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;

    #[test]
    fn spawned_command_is_waited_for_so_it_leaves_no_zombie() {
        let status = spawn_and_reap(&mut Command::new("/usr/bin/true"))
            .unwrap()
            .join()
            .unwrap()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    fn spawn_failure_is_reported_to_the_caller() {
        assert!(spawn_and_reap(&mut Command::new("/nonexistent/wtm-command")).is_err());
    }

    #[test]
    fn a_command_that_outlasts_its_limit_is_stopped_with_its_children() {
        let started = Instant::now();
        let mut slow = Command::new("/bin/sh");
        slow.args(["-c", "sleep 60 & wait"]);

        let error = output_within(&mut slow, &[], Duration::from_millis(30)).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(30));
    }

    #[test]
    fn a_limit_holds_while_a_process_outside_the_group_keeps_the_output_open() {
        let detached = "perl -MPOSIX -e 'POSIX::setsid(); sleep 30' & sleep 60";
        let started = Instant::now();
        let mut slow = Command::new("/bin/sh");
        slow.args(["-c", detached]);

        let error = output_within(&mut slow, &[], Duration::from_secs(2)).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(20));
    }

    #[test]
    fn a_command_within_its_limit_returns_all_it_printed() {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "cat; echo wrong >&2; exit 3"]);

        let output = output_within(&mut command, b"typed", Duration::from_secs(60)).unwrap();

        assert_eq!(output.status.code(), Some(3));
        assert_eq!(output.stdout, b"typed");
        assert_eq!(output.stderr, b"wrong\n");
    }

    #[test]
    fn closing_one_process_group_preserves_another() {
        let mut first =
            OwnedProcess::spawn(Command::new("/bin/sh").args(["-c", "sleep 60 & wait"])).unwrap();
        let mut second = OwnedProcess::spawn(Command::new("/bin/sleep").arg("60")).unwrap();
        first.terminate();
        assert!(first.poll().unwrap().is_some());
        assert!(second.poll().unwrap().is_none());
        first.terminate();
        second.terminate();
    }

    #[test]
    fn terminating_an_exited_process_returns_at_once() {
        let mut exited = OwnedProcess::spawn(&mut Command::new("/usr/bin/true")).unwrap();
        while exited.poll().unwrap().is_none() {
            std::thread::sleep(Duration::from_millis(5));
        }
        let started = Instant::now();
        exited.terminate();
        assert!(started.elapsed() < Duration::from_millis(450));
    }

    #[test]
    fn terminating_a_running_process_stops_waiting_once_its_group_exits() {
        let mut running = OwnedProcess::spawn(Command::new("/bin/sleep").arg("60")).unwrap();
        let started = Instant::now();
        running.terminate();
        assert!(started.elapsed() < Duration::from_millis(450));
        assert!(running.poll().unwrap().is_some());
    }

    #[test]
    fn terminating_kills_a_group_that_ignores_sigterm() {
        let mut stubborn = OwnedProcess::spawn(
            Command::new("/bin/sh")
                .args(["-c", "trap '' TERM; echo ready; read line"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped()),
        )
        .unwrap();
        let mut ready = String::new();
        BufReader::new(stubborn.child_mut().stdout.take().unwrap())
            .read_line(&mut ready)
            .unwrap();
        let group = stubborn.id();
        stubborn.terminate();
        assert!(!platform::tree_alive(group));
    }
}
