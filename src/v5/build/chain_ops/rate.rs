//! Cargo exposes crates.io's next token time in the final upload diagnostic.
//! Follow that clock only after an explicit rejection. New crate names and
//! updates have independent allowances (<https://crates.io/docs/rate-limits>).
use chrono::{DateTime, TimeDelta, Utc};
use std::time::Duration;

use super::{
    blockers, send, sync, BuildEvent, Chain, Group, Outcome, Plan, Registry, Run, Stage, Tx,
};
use std::future::Future;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Bucket {
    NewName,
    Update,
}

impl Bucket {
    /// A timeout, warning or ambiguous result could mean the upload went
    /// through. Only retry the explicit failure for this crate and registry.
    pub(super) fn rejection(
        self,
        log: &str,
        name: &str,
        version: &str,
        now: DateTime<Utc>,
    ) -> Option<DateTime<Utc>> {
        let mut lines = log.lines().rev().map(str::trim).filter(|l| !l.is_empty());
        let response = lines.next()?.strip_prefix(
            "the remote server responded with an error (status 429 Too Many Requests): You have published too many ",
        )?;
        let kind = match self {
            Self::NewName => "new crates",
            Self::Update => "updates to existing crates",
        };
        let value = response
            .strip_prefix(kind)?
            .strip_prefix(" in a short period of time. Please try again after ")?
            .split_once(" and see https://crates.io/docs/rate-limits")?
            .0;
        if lines.next()? != "Caused by:"
            || lines.next()?
                != format!(
                    "error: failed to publish {name} v{version} to registry at https://crates.io"
                )
            || log.lines().any(|l| l.trim_start().starts_with("Uploaded "))
        {
            return None;
        }
        let deadline = DateTime::parse_from_rfc2822(value).ok()?.to_utc();
        // Allow for whole-second timestamps and a small clock skew. Refuse
        // an implausible delay or an immediate retry loop.
        if deadline < now - TimeDelta::seconds(5) || deadline > now + TimeDelta::hours(1) {
            return None;
        }
        Some(deadline.max(now) + TimeDelta::seconds(3))
    }
}

#[derive(Default)]
pub(super) struct Pace {
    new_name: Option<DateTime<Utc>>,
    update: Option<DateTime<Utc>>,
}

impl Pace {
    const fn slot(&mut self, bucket: Bucket) -> &mut Option<DateTime<Utc>> {
        match bucket {
            Bucket::NewName => &mut self.new_name,
            Bucket::Update => &mut self.update,
        }
    }

    fn uploaded(&mut self, bucket: Bucket, now: DateTime<Utc>) {
        let slot = self.slot(bucket);
        if let Some(previous) = *slot {
            let seconds = match bucket {
                Bucket::NewName => 600,
                Bucket::Update => 60,
            };
            // Refills follow the registry's last refill, independent of
            // upload and confirmation latency. Never accumulate that delay.
            *slot = Some((previous + TimeDelta::seconds(seconds)).max(now));
        }
    }
}

async fn wait(tx: &Tx, run: &mut Run, until: DateTime<Utc>) -> Result<(), String> {
    run.status.retry_at = Some(until.to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
    run.update(Stage::Waiting)?;
    send(
        tx,
        BuildEvent::PublishProgress {
            progress: run.status.clone(),
        },
    );
    while let Ok(left) = (until - Utc::now()).to_std() {
        if run.stopping()? {
            break;
        }
        tokio::time::sleep(left.min(Duration::from_secs(1))).await;
    }
    Ok(())
}

#[derive(Debug)]
pub(super) enum Failure {
    Stopped,
    Blocked(&'static str, String),
    Upload,
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Self::Blocked("io", message)
    }
}

pub(super) async fn upload<F: Future<Output = Outcome>>(
    tx: &Tx,
    run: &mut Run,
    pace: &mut Pace,
    chain: &Chain,
    g: &Group,
    sources: &sync::Sources,
    plan: &Plan,
    registry: &Registry,
    mut attempt: impl FnMut(u32) -> F,
) -> Result<(), Failure> {
    run.status.current = g
        .crates
        .iter()
        .map(|&i| chain.crates[i].name.clone())
        .collect();
    run.status.attempt = 1;
    loop {
        if run.stopping()? {
            return Err(Failure::Stopped);
        }
        if let Some(bucket) = g.bucket {
            let c = &chain.crates[g.crates[0]];
            if let Some(until) = pace.slot(bucket).filter(|until| *until > Utc::now()) {
                wait(tx, run, until).await?;
                if run.stopping()? {
                    return Err(Failure::Stopped);
                }
            }
            // Never claim a version registered by someone else during a wait,
            // nor assume a formerly unused name is still available.
            if sync::pending(registry, c)
                .await
                .map_err(|e| Failure::Blocked("registry", e))?
                != Some(bucket)
            {
                return Err(Failure::Blocked("registry_changed", format!(
                    "{} {}: registry changed after planning. Check ownership and the release before resuming.",
                    c.name, c.version
                )));
            }
            sources
                .check(&g.repo_dir)
                .map_err(|e| Failure::Blocked("source_changed", e))?;
            let dirty = blockers(c, false, plan)
                .await
                .map_err(|e| Failure::Blocked("dirty", e))?;
            if !dirty.is_empty() {
                return Err(Failure::Blocked(
                    "dirty",
                    format!("{}: {}", c.name, dirty.join(", ")),
                ));
            }
        }
        plan.check()
            .map_err(|e| Failure::Blocked("sync_failed", e))?;
        if run.stopping()? {
            return Err(Failure::Stopped);
        }
        run.update(Stage::Uploading)?;
        match attempt(run.status.attempt).await {
            Outcome::Ok => {
                if let Some(bucket) = g.bucket {
                    pace.uploaded(bucket, Utc::now());
                }
                return Ok(());
            }
            Outcome::Rejected(until) => {
                let Some(bucket) = g.bucket else {
                    return Err(Failure::Upload);
                };
                *pace.slot(bucket) = Some(until);
                run.status.attempt += 1;
            }
            Outcome::Failed => return Err(Failure::Upload),
        }
    }
}

#[cfg(test)]
mod tests;
