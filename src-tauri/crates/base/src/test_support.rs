use std::path::Path;
use std::process::Command;

/// Writes the file from a child process. A process that another test forks meanwhile would inherit
/// a descriptor opened here, and Linux refuses to run a file that is open for writing.
pub fn write_executable(path: &Path, contents: &str) {
    let output = Command::new("/bin/sh")
        .args(["-c", "printf %s \"$2\" > \"$1\" && chmod 755 \"$1\"", "sh"])
        .arg(path)
        .arg(contents)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn executables_run_while_other_threads_start_processes() {
        let dir = std::env::temp_dir().join(format!("wtm-executables-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::thread::scope(|scope| {
            for thread in 0..8 {
                let dir = &dir;
                scope.spawn(move || {
                    for index in 0..25 {
                        let program = dir.join(format!("{thread}-{index}"));
                        write_executable(&program, "#!/bin/sh\nexit 0\n");
                        assert!(Command::new(&program).status().unwrap().success());
                    }
                });
            }
        });
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
