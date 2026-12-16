//! The brain as a hidden child of the app: no console window, its output in
//! a log file, and a job object so it ends when the app ends, even if the
//! app crashes. The key goes to this process only, in its environment.

use std::net::{SocketAddr, TcpStream};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
};

use crate::app::{self, BRAIN_PORT};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const READY_TIMEOUT: Duration = Duration::from_secs(45);

pub struct Brain {
    child: Child,
    job: HANDLE,
    started: SystemTime,
    /// The planner it runs (`FREEFALL_PROVIDER`).
    pub spec: String,
}

/// The folder for the app's settings and the brain's log.
pub fn data_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("Freefall"))
}

pub fn log_path() -> Option<PathBuf> {
    data_dir().map(|d| d.join("brain.log"))
}

fn addr() -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], BRAIN_PORT))
}

/// Something already answers on the brain's port (another brain, perhaps one
/// started by hand). The app never talks to a brain it did not start.
pub fn port_in_use() -> bool {
    TcpStream::connect_timeout(&addr(), Duration::from_millis(300)).is_ok()
}

impl Brain {
    /// Start `python -m freefall serve` from `repo` and wait until it listens
    /// and has written a fresh token.
    /// `keys`: the variables and values the brain gets, nothing else.
    pub fn start(repo: &Path, spec: &str, keys: &[(&'static str, String)]) -> Result<Brain, String> {
        // A brain this app just stopped can hold the port for a moment.
        let free_by = Instant::now() + Duration::from_secs(3);
        while port_in_use() && Instant::now() < free_by {
            std::thread::sleep(Duration::from_millis(200));
        }
        if port_in_use() {
            return Err(format!(
                "Another program is already using port {BRAIN_PORT} (perhaps a Freefall brain started by hand). Close it, then press Start brain."
            ));
        }
        // The port is free, so any token file left by a brain that was
        // killed is stale: remove it. The new brain writes its own.
        if let Some(p) = freefall_client_core::transport::token_path(BRAIN_PORT) {
            let _ = std::fs::remove_file(p);
        }
        let log = log_path().ok_or("LOCALAPPDATA is not set")?;
        if let Some(dir) = log.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        }
        let out = std::fs::File::create(&log).map_err(|e| format!("cannot write {}: {e}", log.display()))?;
        let err = out.try_clone().map_err(|e| e.to_string())?;
        let started = SystemTime::now();
        let mut cmd = Command::new(app::venv_python(repo));
        cmd.args(app::brain_args())
            .current_dir(repo)
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err)
            .creation_flags(CREATE_NO_WINDOW);
        let (set, remove) = app::brain_env(spec, keys);
        for name in remove {
            cmd.env_remove(name);
        }
        for (name, value) in set {
            cmd.env(name, value);
        }
        let job = kill_on_close_job()?;
        let child = cmd.spawn().map_err(|e| format!("cannot start the brain: {e}"))?;
        let mut brain = Brain {
            child,
            job,
            started,
            spec: spec.to_string(),
        };
        // SAFETY: the child's process handle is valid while `child` lives.
        let assigned = unsafe { AssignProcessToJobObject(job, HANDLE(brain.child.as_raw_handle())) };
        if assigned.is_err() {
            return Err("cannot tie the brain to the app (job object)".into());
        }
        brain.wait_ready()?;
        Ok(brain)
    }

    fn wait_ready(&mut self) -> Result<(), String> {
        let started = self.started;
        let token = freefall_client_core::transport::token_path(BRAIN_PORT);
        let deadline = Instant::now() + READY_TIMEOUT;
        while Instant::now() < deadline {
            if let Ok(Some(status)) = self.child.try_wait() {
                return Err(format!("the brain stopped at once ({status}). {}", log_tail()));
            }
            let fresh = token
                .as_ref()
                .and_then(|p| std::fs::metadata(p).ok())
                .and_then(|m| m.modified().ok())
                .is_some_and(|t| t >= started - Duration::from_secs(1));
            if fresh && port_in_use() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        Err(format!("the brain did not start within {} seconds. {}", READY_TIMEOUT.as_secs(), log_tail()))
    }

    pub fn running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

impl Drop for Brain {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        // SAFETY: our own job handle, closed once. Closing it ends the
        // brain's own python too (the venv launcher starts a second one).
        unsafe {
            let _ = CloseHandle(self.job);
        }
        // A killed brain cannot remove its token file: remove the one it
        // wrote, never an older or newer brain's.
        if let Some(p) = freefall_client_core::transport::token_path(BRAIN_PORT)
            && std::fs::metadata(&p)
                .and_then(|m| m.modified())
                .is_ok_and(|t| t + Duration::from_secs(1) >= self.started)
        {
            let _ = std::fs::remove_file(p);
        }
    }
}

fn kill_on_close_job() -> Result<HANDLE, String> {
    // SAFETY: plain Win32 calls with owned, valid arguments.
    unsafe {
        let job = CreateJobObjectW(None, None).map_err(|e| format!("job object: {e}"))?;
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const _,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
        .map_err(|e| format!("job object: {e}"))?;
        Ok(job)
    }
}

/// The last lines of the brain's log, for an error message. The brain
/// scrubs keys from its own output before it writes it.
fn log_tail() -> String {
    let text = log_path().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let tail = lines[lines.len().saturating_sub(3)..].join(" | ");
    if tail.is_empty() {
        "The brain wrote nothing to its log.".into()
    } else {
        format!("Its log says: {tail}")
    }
}
