use std::process::Child;

pub(super) fn stop(host: &mut Child) {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        use rustix::process::{Pid, Signal, getpgid, getpgrp, kill_process_group};

        // launch() uses process_group(0). Only address that group while we
        // still own its unreaped leader. Separate sessions (including
        // intentional background work) are outside this shutdown boundary.
        if !matches!(host.try_wait(), Ok(None)) {
            return;
        }
        let leader = Pid::from_child(host);
        if leader.as_raw_pid() > 1
            && leader != getpgrp()
            && getpgid(Some(leader)) == Ok(leader)
            && kill_process_group(leader, Signal::KILL).is_ok()
        {
            return;
        }
    }
    let _ = host.kill();
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod tests {
    use super::*;
    use std::{
        os::unix::process::{CommandExt, ExitStatusExt},
        process::Command,
        time::{Duration, Instant},
    };

    struct Fixture(Child);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn sleep() -> Command {
        let mut cmd = Command::new("/bin/sleep");
        cmd.arg("15");
        cmd
    }

    fn killed(child: &mut Fixture) {
        let start = Instant::now();
        loop {
            if let Some(exit) = child.0.try_wait().unwrap() {
                assert_eq!(exit.signal(), Some(9));
                return;
            }
            assert!(start.elapsed() < Duration::from_secs(3));
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn forced_shutdown_targets_the_live_private_group_only() {
        let mut leader = Fixture(sleep().process_group(0).spawn().unwrap());
        let group = leader.0.id() as i32;
        let mut member = Fixture(sleep().process_group(group).spawn().unwrap());
        let mut session = sleep();
        // SAFETY: setsid is async-signal-safe. No allocation or locking
        // after fork. Only this inert test child changes session.
        unsafe {
            session.pre_exec(|| rustix::process::setsid().map(|_| ()).map_err(Into::into));
        }
        let mut separate = Fixture(session.spawn().unwrap());
        stop(&mut leader.0);
        killed(&mut member);
        killed(&mut leader);
        assert!(separate.0.try_wait().unwrap().is_none());
    }

    #[test]
    fn a_nonleader_never_targets_its_siblings() {
        let mut leader = Fixture(sleep().process_group(0).spawn().unwrap());
        let mut member = Fixture(sleep().process_group(leader.0.id() as i32).spawn().unwrap());
        stop(&mut member.0);
        killed(&mut member);
        assert!(leader.0.try_wait().unwrap().is_none());
    }
}
