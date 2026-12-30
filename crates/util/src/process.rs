use anyhow::{Context as _, Result};
use std::process::Stdio;

/// A wrapper around `smol::process::Child` that ensures all subprocesses
/// are killed when the process is terminated: on Unix by using process
/// groups, and on Windows by using job objects.
///
/// On Windows, dropping this struct closes the job object handle, which
/// terminates all processes in the job. This also applies when the Zed
/// process exits for any reason (including crashes), since the OS closes
/// its handles, so spawned process trees can never outlive Zed.
pub struct Child {
    process: smol::process::Child,
    #[cfg(windows)]
    job: Option<windows_job::JobObject>,
    #[cfg(not(windows))]
    parent_exit_watcher: Option<ParentExitWatcher>,
}

/// A shell that waits for the pipe to this process to close, which the OS does
/// however this process ends, and then kills the watched process group.
#[cfg(not(windows))]
struct ParentExitWatcher(smol::process::Child);

#[cfg(not(windows))]
impl ParentExitWatcher {
    /// With a grace period, the group is first asked to terminate and gets that
    /// many seconds to do so.
    fn new(process_group: u32, grace_period_seconds: u32) -> Result<Self> {
        const SCRIPT: &str = r#"
            read -r _
            if [ "$2" -gt 0 ]; then
                kill -s TERM -- "-$1"
                sleep "$2"
            fi
            kill -s KILL -- "-$1"
        "#;
        let mut command = std::process::Command::new("/bin/sh");
        command
            .args(["-c", SCRIPT, "sh"])
            .arg(process_group.to_string())
            .arg(grace_period_seconds.to_string())
            .current_dir("/");
        // Whatever signals this process's group must not take the watcher with it.
        crate::set_pre_exec_to_start_new_session(&mut command);
        let watcher = smol::process::Command::from(command)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("failed to spawn the parent exit watcher")?;
        Ok(Self(watcher))
    }
}

#[cfg(not(windows))]
impl Drop for ParentExitWatcher {
    fn drop(&mut self) {
        // The pipe closes right after this, and a shell that is still alive then
        // would kill the group.
        if let Err(error) = self.0.kill() {
            log::error!("failed to stop the parent exit watcher: {error}");
        }
    }
}

impl std::ops::Deref for Child {
    type Target = smol::process::Child;

    fn deref(&self) -> &Self::Target {
        &self.process
    }
}

impl std::ops::DerefMut for Child {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.process
    }
}

impl Child {
    #[cfg(not(windows))]
    pub fn spawn(
        mut command: std::process::Command,
        stdin: Stdio,
        stdout: Stdio,
        stderr: Stdio,
    ) -> Result<Self> {
        crate::set_pre_exec_to_start_new_session(&mut command);
        let mut command = smol::process::Command::from(command);
        let process = command
            .stdin(stdin)
            .stdout(stdout)
            .stderr(stderr)
            .spawn()
            .with_context(|| {
                format!(
                    "failed to spawn command {}",
                    crate::redact::redact_command(&format!("{command:?}"))
                )
            })?;
        Ok(Self {
            process,
            parent_exit_watcher: None,
        })
    }

    /// Makes sure the process group does not outlive this process, even when
    /// this process crashes or is killed. On Windows, job objects already do
    /// this for every child.
    pub fn kill_on_parent_exit(&mut self) -> Result<()> {
        #[cfg(not(windows))]
        {
            self.parent_exit_watcher = Some(ParentExitWatcher::new(self.process.id(), 0)?);
        }
        Ok(())
    }

    #[cfg(windows)]
    pub fn spawn(
        command: std::process::Command,
        stdin: Stdio,
        stdout: Stdio,
        stderr: Stdio,
    ) -> Result<Self> {
        let mut command = smol::process::Command::from(command);
        let process = command
            .stdin(stdin)
            .stdout(stdout)
            .stderr(stderr)
            .spawn()
            .with_context(|| {
                format!(
                    "failed to spawn command {}",
                    crate::redact::redact_command(&format!("{command:?}"))
                )
            })?;

        // Assign the child to a job object configured to kill the entire
        // process tree when the last job handle is closed, so descendants
        // (e.g. node workers and MCP servers spawned by agent servers) are
        // reaped even if the direct child doesn't clean them up. Any process
        // the child spawns after this assignment is automatically part of the
        // job.
        //
        // There is a small race: descendants the child spawns between the
        // `spawn()` call returning and the assignment below escape the job.
        // Closing it fully would require creating the process suspended
        // (`CREATE_SUSPENDED`), assigning it, then resuming it, which the
        // std/smol process APIs don't support without reimplementing process
        // creation. The window is microseconds, and the children we care
        // about (`npx`, `node`, etc.) take far longer to load their runtime
        // and spawn anything, so in practice nothing escapes.
        let job = windows_job::JobObject::new()
            .and_then(|job| {
                job.assign_process(process.id())?;
                Ok(job)
            })
            .map_err(|error| {
                log::error!("failed to assign spawned process to a job object: {error:#}");
            })
            .ok();

        Ok(Self { process, job })
    }

    /// Consumes the child, draining its stdout/stderr and waiting for it to
    /// exit, then returns the collected output.
    pub async fn output(self) -> Result<std::process::Output> {
        // NOTE: Keep `self` alive across this await, do not destructure it to
        // pull `process` out first. On Windows that drops the job object early,
        // which triggers `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` and kills the
        // child before `output()` finishes collecting its stdout/stderr.
        Ok(self.process.output().await?)
    }

    #[cfg(not(windows))]
    pub fn kill(&mut self) -> Result<()> {
        let pid = self.process.id();
        unsafe {
            libc::killpg(pid as i32, libc::SIGKILL);
        }
        self.parent_exit_watcher = None;
        Ok(())
    }

    #[cfg(windows)]
    pub fn kill(&mut self) -> Result<()> {
        if let Some(job) = &self.job {
            job.terminate()
        } else {
            self.process.kill()?;
            Ok(())
        }
    }
}

/// A process that is killed together with everything it spawned when this is
/// dropped, and that does not outlive this process, even when this process
/// crashes or is killed.
pub struct ProcessTree {
    process: crate::command::Child,
    #[cfg(windows)]
    _job: Option<windows_job::JobObject>,
    #[cfg(not(windows))]
    _parent_exit_watcher: Option<ParentExitWatcher>,
}

impl ProcessTree {
    /// Time to finish up for a process that this process left behind.
    #[cfg(not(windows))]
    const GRACE_PERIOD_SECONDS: u32 = 2;

    /// The command must come from
    /// [`new_command_in_new_process_group`](crate::command::new_command_in_new_process_group).
    pub fn spawn(command: &mut crate::command::Command) -> std::io::Result<Self> {
        let process = command.spawn()?;

        #[cfg(windows)]
        let _job = windows_job::JobObject::new()
            .and_then(|job| {
                job.assign_process(process.id())?;
                Ok(job)
            })
            .map_err(|error| {
                log::error!("failed to assign spawned process to a job object: {error:#}");
            })
            .ok();

        #[cfg(not(windows))]
        let _parent_exit_watcher = ParentExitWatcher::new(process.id(), Self::GRACE_PERIOD_SECONDS)
            .map_err(|error| log::error!("{error:#}"))
            .ok();

        Ok(Self {
            process,
            #[cfg(windows)]
            _job,
            #[cfg(not(windows))]
            _parent_exit_watcher,
        })
    }
}

impl std::ops::Deref for ProcessTree {
    type Target = crate::command::Child;

    fn deref(&self) -> &Self::Target {
        &self.process
    }
}

impl std::ops::DerefMut for ProcessTree {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.process
    }
}

#[cfg(not(windows))]
impl Drop for ProcessTree {
    fn drop(&mut self) {
        // This fails when the whole group has already exited, which is fine.
        unsafe {
            libc::killpg(self.process.id() as i32, libc::SIGKILL);
        }
    }
}

#[cfg(all(test, not(windows)))]
mod unix_tests {
    use super::*;
    use crate::command::{Stdio as CommandStdio, new_command_in_new_process_group};
    use futures::{AsyncBufReadExt as _, io::BufReader};
    use std::{
        os::unix::process::ExitStatusExt as _,
        time::{Duration, Instant},
    };

    /// Returns a shell that ignores SIGTERM, and the pid of its child, which does too.
    fn spawn_stubborn_tree() -> (ProcessTree, i32) {
        let mut command = new_command_in_new_process_group("/bin/sh");
        command
            .args(["-c", "trap '' TERM; sleep 60 & echo $!; wait"])
            .stdin(CommandStdio::null())
            .stdout(CommandStdio::piped())
            .stderr(CommandStdio::null());
        let mut tree = ProcessTree::spawn(&mut command).expect("failed to spawn the tree");
        let stdout = tree.stdout.take().expect("no stdout");
        let mut line = String::new();
        smol::block_on(BufReader::new(stdout).read_line(&mut line))
            .expect("failed to read the grandchild's pid");
        let grandchild = line.trim().parse().expect("invalid pid");
        assert!(is_alive(grandchild));
        (tree, grandchild)
    }

    fn is_alive(pid: i32) -> bool {
        unsafe { libc::kill(pid, 0) == 0 }
    }

    fn assert_exits(pid: i32) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while is_alive(pid) {
            assert!(Instant::now() < deadline, "process {pid} is still alive");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn test_process_tree_is_killed_when_parent_exits() {
        let (mut tree, grandchild) = spawn_stubborn_tree();
        let watcher = tree._parent_exit_watcher.as_mut().expect("no watcher");
        // The OS closes this pipe when the parent exits.
        drop(watcher.0.stdin.take());

        assert_exits(grandchild);
        let status = smol::block_on(tree.status()).expect("failed to get the status");
        assert_eq!(status.signal(), Some(libc::SIGKILL));
    }

    #[test]
    fn test_dropping_a_process_tree_kills_grandchildren() {
        let (tree, grandchild) = spawn_stubborn_tree();
        let child = tree.id() as i32;
        drop(tree);

        assert_exits(grandchild);
        assert_exits(child);
    }

    fn spawn_sleep() -> Child {
        let mut command = std::process::Command::new("sleep");
        command.arg("60");
        let mut child = Child::spawn(command, Stdio::null(), Stdio::null(), Stdio::null())
            .expect("failed to spawn sleep");
        child
            .kill_on_parent_exit()
            .expect("failed to watch the parent");
        child
    }

    #[test]
    fn test_child_is_killed_when_parent_exits() {
        let mut child = spawn_sleep();
        let watcher = child.parent_exit_watcher.as_mut().expect("no watcher");
        // The OS closes this pipe when the parent exits.
        drop(watcher.0.stdin.take());

        let deadline = Instant::now() + Duration::from_secs(5);
        let status = loop {
            if let Some(status) = child.try_status().expect("failed to get the status") {
                break status;
            }
            assert!(Instant::now() < deadline, "child outlived its parent");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(status.signal(), Some(libc::SIGKILL));
    }

    #[test]
    fn test_dropping_the_watcher_leaves_the_child_running() {
        let mut child = spawn_sleep();
        child.parent_exit_watcher = None;
        std::thread::sleep(Duration::from_millis(200));
        let status = child.try_status().expect("failed to get the status");
        child.kill().expect("failed to kill the child");
        assert_eq!(status, None);
    }
}

#[cfg(windows)]
mod windows_job {
    use crate::ResultExt as _;
    use anyhow::{Context as _, Result};
    use windows::Win32::{
        Foundation::{CloseHandle, HANDLE},
        System::{
            JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
                SetInformationJobObject, TerminateJobObject,
            },
            Threading::{OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE},
        },
    };

    /// A Win32 job object configured with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`:
    /// all processes assigned to the job (and their descendants) are terminated
    /// when the last handle to the job is closed, which happens when this struct
    /// is dropped, or when the OS closes the owning process's handles after it
    /// exits for any reason.
    pub(crate) struct JobObject(HANDLE);

    // SAFETY: Job object handles can be used from any thread.
    unsafe impl Send for JobObject {}
    unsafe impl Sync for JobObject {}

    impl JobObject {
        pub(crate) fn new() -> Result<Self> {
            unsafe {
                let job =
                    Self(CreateJobObjectW(None, None).context("failed to create job object")?);
                let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                SetInformationJobObject(
                    job.0,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const _,
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
                .context("failed to set job object limits")?;
                Ok(job)
            }
        }

        pub(crate) fn assign_process(&self, pid: u32) -> Result<()> {
            unsafe {
                let process = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, false, pid)
                    .context("failed to open process")?;
                let result = AssignProcessToJobObject(self.0, process)
                    .context("failed to assign process to job object");
                CloseHandle(process).log_err();
                result
            }
        }

        pub(crate) fn terminate(&self) -> Result<()> {
            unsafe { TerminateJobObject(self.0, 1).context("failed to terminate job object") }
        }
    }

    impl Drop for JobObject {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0).log_err();
            }
        }
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// Spawns a process tree `powershell -> ping` via `Child::spawn` and
    /// returns the `Child` along with the pid of the grandchild (`ping`).
    fn spawn_process_tree(temp_dir: &std::path::Path) -> (Child, u32) {
        let pid_file = temp_dir.join("grandchild_pid");
        let mut command = std::process::Command::new("powershell.exe");
        command.args(["-NoProfile", "-Command"]).arg(format!(
            "$p = Start-Process -FilePath ping.exe -ArgumentList @('-n','60','127.0.0.1') -PassThru -WindowStyle Hidden; \
             Set-Content -LiteralPath '{}' -Value $p.Id; \
             Wait-Process -Id $p.Id",
            pid_file.display()
        ));
        let child = Child::spawn(command, Stdio::null(), Stdio::null(), Stdio::null())
            .expect("failed to spawn powershell");

        let deadline = Instant::now() + Duration::from_secs(5);
        let grandchild_pid = loop {
            if let Ok(contents) = std::fs::read_to_string(&pid_file)
                && let Ok(pid) = contents.trim().parse::<u32>()
            {
                break pid;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for grandchild pid file"
            );
            std::thread::sleep(Duration::from_millis(50));
        };
        assert!(
            process_is_alive(grandchild_pid),
            "grandchild should be alive after spawning"
        );
        (child, grandchild_pid)
    }

    fn process_is_alive(pid: u32) -> bool {
        use windows::Win32::{
            Foundation::{CloseHandle, STILL_ACTIVE},
            System::Threading::{
                GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
            },
        };

        unsafe {
            let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
                return false;
            };
            let mut exit_code = 0u32;
            let alive = GetExitCodeProcess(handle, &mut exit_code).is_ok()
                && exit_code == STILL_ACTIVE.0 as u32;
            CloseHandle(handle).expect("failed to close process handle");
            alive
        }
    }

    fn assert_process_exits(pid: u32, message: &str) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while process_is_alive(pid) {
            assert!(Instant::now() < deadline, "{message} (pid {pid})");
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    #[test]
    fn test_kill_terminates_grandchildren() {
        let temp_dir = tempfile::tempdir().unwrap();
        let (mut child, grandchild_pid) = spawn_process_tree(temp_dir.path());

        child.kill().expect("failed to kill child");

        assert_process_exits(
            grandchild_pid,
            "grandchild should be terminated after killing the child",
        );
    }

    #[test]
    fn test_drop_terminates_grandchildren() {
        let temp_dir = tempfile::tempdir().unwrap();
        let (child, grandchild_pid) = spawn_process_tree(temp_dir.path());

        drop(child);

        assert_process_exits(
            grandchild_pid,
            "grandchild should be terminated after dropping the child",
        );
    }
}
