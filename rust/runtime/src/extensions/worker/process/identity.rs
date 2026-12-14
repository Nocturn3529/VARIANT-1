use serde_json::Value;
use std::path::Path;
use variant1_execution_hosts::Process;

pub(super) fn source_venv(packaged: bool, executable: Option<&Path>) -> bool {
    !packaged
        && executable.is_some_and(|path| {
            path.is_absolute() && path.ends_with("backend/.venv/Scripts/python.exe")
        })
}

pub(super) fn worker_pid(proc: &Process, reported: &Value, source_venv: bool) -> Option<u32> {
    verified(proc.pid(), reported, cfg!(windows) && source_venv, || {
        let members = proc.active_process_ids().ok()?;
        proc.try_wait().ok()?.is_none().then_some(members)
    })
}

fn verified(
    launcher: u32,
    reported: &Value,
    may_redirect: bool,
    live_job: impl FnOnce() -> Option<Vec<u32>>,
) -> Option<u32> {
    let pid = u32::try_from(reported.as_u64()?)
        .ok()
        .filter(|pid| *pid > 1)?;
    if pid == launcher {
        return Some(pid);
    }
    if !may_redirect {
        return None;
    }
    let members = live_job()?;
    (members.len() == 2 && members.contains(&launcher) && members.contains(&pid)).then_some(pid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_the_checkout_venv_can_admit_a_redirected_interpreter() {
        let root = std::env::current_dir().unwrap().join("Test folder 東京");
        let python = root.join("backend/.venv/Scripts/python.exe");
        assert!(source_venv(false, Some(&python)));
        assert!(!source_venv(true, Some(&python)));
        assert!(!source_venv(false, None));
        assert!(!source_venv(
            false,
            Some(Path::new("backend/.venv/Scripts/python.exe"))
        ));
        assert!(!source_venv(false, Some(&root.join("python.exe"))));
        assert!(!source_venv(
            false,
            Some(&root.join("backend/.venv/bin/python"))
        ));
        assert!(!source_venv(
            true,
            Some(&root.join("bin/variant1-worker.exe"))
        ));
    }

    #[test]
    fn direct_launches_require_the_exact_pid_without_querying_the_job() {
        for may_redirect in [false, true] {
            assert_eq!(
                verified(41, &json!(41), may_redirect, || unreachable!()),
                Some(41)
            );
        }
        assert_eq!(verified(41, &json!(42), false, || unreachable!()), None);
        for invalid in [
            json!(null),
            json!(true),
            json!("42"),
            json!(-1),
            json!(0),
            json!(1),
            json!(42.0),
            json!(4_294_967_338u64),
        ] {
            assert_eq!(verified(41, &invalid, true, || unreachable!()), None);
        }
    }

    #[test]
    fn a_redirector_reports_its_only_interpreter_in_the_same_live_job() {
        let actual = |members| verified(41, &json!(42), true, || members);
        for members in [vec![41, 42], vec![42, 41]] {
            assert_eq!(actual(Some(members)), Some(42));
        }
        assert_eq!(actual(None), None);
        for members in [
            vec![],
            vec![41],
            vec![42],
            vec![41, 41],
            vec![42, 42],
            vec![41, 43],
            vec![43, 42],
            vec![41, 42, 43],
        ] {
            assert_eq!(actual(Some(members)), None);
        }
    }
}
