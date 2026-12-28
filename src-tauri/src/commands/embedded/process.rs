use wtm_base::server_process::ServerProcess;

use super::registry::Lease;

/// A task's own server: closing the task stops it.
impl Lease for ServerProcess {
    fn running(&self) -> bool {
        ServerProcess::running(self)
    }

    fn interrupt(&self) {
        self.stop();
    }

    fn terminate(&self) -> Result<(), String> {
        self.stop();
        Ok(())
    }

    fn retire(&self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_task_server_is_never_shared() {
        let server = ServerProcess::default();
        assert!(!Lease::shares_server(&server, &ServerProcess::default()));
        Lease::terminate(&server).unwrap();
        assert!(server.stopped());
    }
}
