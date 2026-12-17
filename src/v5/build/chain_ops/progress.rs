//! A workspace publish outlives its RPC stream. Keep the workspace lock in
//! the worker, and a small, atomic receipt for another connection to read.
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{err, send, BuildEvent, PublishArgs, Tx};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Planning,
    Rehearsing,
    Uploading,
    Waiting,
    Confirming,
    Complete,
    Failed,
    Stopped,
    Interrupted,
}

impl Stage {
    const fn active(self) -> bool {
        matches!(
            self,
            Self::Planning | Self::Rehearsing | Self::Uploading | Self::Waiting | Self::Confirming
        )
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct Progress {
    pub workspace: String,
    pub run: String,
    pub execute: bool,
    pub state: Stage,
    pub planned: u32,
    pub skipped: u32,
    pub verified: u32,
    pub published: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unconfirmed: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure_code: Option<String>,
    pub current: Vec<String>,
    pub attempt: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_at: Option<String>,
    pub stop_requested: bool,
}

fn key(root: &Path, workspace: &str) -> PathBuf {
    root.join(format!("{:x}", Sha256::digest(workspace)))
}

fn open_lock(path: &Path) -> io::Result<File> {
    File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path.with_extension("lock"))
}

// A late request for an earlier run must never cancel its successor.
fn stop_file(path: &Path, run: &str) -> PathBuf {
    path.with_extension(format!("{:x}.stop", Sha256::digest(run)))
}

pub fn inspect(root: &Path, workspace: &str, stop: Option<&str>) -> Result<BuildEvent, String> {
    let path = key(root, workspace);
    let mut progress: Progress = serde_json::from_slice(
        &fs::read(path.with_extension("json"))
            .map_err(|e| format!("{workspace}: no readable publish status: {e}"))?,
    )
    .map_err(|e| e.to_string())?;
    let marker = stop_file(&path, &progress.run);
    if progress.state.active() {
        let lock = open_lock(&path).map_err(|e| e.to_string())?;
        match lock.try_lock() {
            Ok(()) => {
                // The worker died without recording a result. Never restart
                // it implicitly or infer an upload from a stale file.
                if matches!(progress.state, Stage::Uploading | Stage::Confirming) {
                    progress.unconfirmed.clone_from(&progress.current);
                }
                progress.state = Stage::Interrupted;
                progress.retry_at = None;
            }
            Err(fs::TryLockError::WouldBlock) => {}
            Err(fs::TryLockError::Error(e)) => return Err(e.to_string()),
        }
    }
    if let Some(run) = stop {
        if run != progress.run || !progress.state.active() {
            return Err(format!("{workspace}: {run} is not the active release"));
        }
        File::create(&marker).map_err(|e| e.to_string())?;
    }
    progress.stop_requested = marker.try_exists().map_err(|e| e.to_string())?;
    Ok(BuildEvent::PublishProgress { progress })
}

pub(super) struct Run {
    _lock: File,
    path: PathBuf,
    pub status: Progress,
}

impl Run {
    pub(super) fn start(a: &PublishArgs) -> Result<Self, (&'static str, String)> {
        let root = a
            .log_dir
            .parent()
            .ok_or_else(|| ("io", "missing publish root".to_owned()))?;
        let workspace = a
            .workspace
            .clone()
            .unwrap_or_else(|| a.repos.first().map(|r| r.0.clone()).unwrap_or_default());
        let path = key(root, &workspace);
        let io = |e: io::Error| ("io", e.to_string());
        fs::create_dir_all(root).map_err(io)?;
        let lock = open_lock(&path).map_err(io)?;
        lock.try_lock().map_err(|e| match e {
            fs::TryLockError::WouldBlock => (
                "publish_busy",
                format!(
                    "{workspace}: a release is active. Use build publish_status --name {workspace}"
                ),
            ),
            fs::TryLockError::Error(e) => io(e),
        })?;
        let run = a
            .log_dir
            .file_name()
            .ok_or_else(|| ("io", "missing run id".to_owned()))?
            .to_string_lossy()
            .into_owned();
        let release = Self {
            _lock: lock,
            path,
            status: Progress {
                workspace,
                run,
                execute: a.execute,
                state: Stage::Planning,
                planned: 0,
                skipped: 0,
                verified: 0,
                published: vec![],
                unconfirmed: vec![],
                failure_code: None,
                current: vec![],
                attempt: 0,
                retry_at: None,
                stop_requested: false,
            },
        };
        release.save().map_err(io)?;
        Ok(release)
    }

    fn save(&self) -> io::Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(self.path.parent().unwrap())?;
        file.write_all(&serde_json::to_vec(&self.status)?)?;
        file.persist(self.path.with_extension("json"))?;
        Ok(())
    }

    pub(super) fn update(&mut self, stage: Stage) -> Result<(), String> {
        self.status.state = stage;
        if stage != Stage::Waiting {
            self.status.retry_at = None;
        }
        self.save()
            .map_err(|e| format!("recording publish status: {e}"))
    }

    pub(super) fn stopping(&self) -> Result<bool, String> {
        stop_file(&self.path, &self.status.run)
            .try_exists()
            .map_err(|e| e.to_string())
    }

    pub(super) fn fail(&mut self, tx: &Tx, code: &str, message: impl Into<String>) {
        self.status.failure_code = Some(code.into());
        err(tx, code, message);
    }

    pub(super) fn stopped(&mut self, tx: &Tx) {
        self.status.stop_requested = true;
        if let Err(e) = self.update(Stage::Stopped) {
            err(tx, "io", e);
        }
        err(
            tx,
            "publish_stopped",
            format!("{} stopped before the next upload", self.status.run),
        );
    }

    pub(super) fn complete(&mut self, tx: &Tx, summary: BuildEvent) {
        self.status.current.clear();
        self.status.attempt = 0;
        if let Err(e) = self.update(Stage::Complete) {
            err(tx, "io", e);
        }
        send(tx, summary);
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        if self.status.state.active() {
            let _ = self.update(Stage::Failed);
        }
    }
}
