//! Fork repositories on GitHub into another organization.
//!
//! One repository at a time, each on its own: what is already a fork of its
//! source is left as it is, a name the destination holds for something else
//! is refused, and nothing is asked of GitHub but reads until `execute`.

use std::path::Path;

use super::pr::{api_error, api_root, token};

pub struct Args {
    /// The owner the repositories are forked from.
    pub from: String,
    /// The organization the forks are made in.
    pub to: String,
    pub names: Vec<String>,
    pub execute: bool,
}

/// What became of one repository.
pub struct Fork {
    pub name: String,
    /// `planned` (it would be forked), `forked`, `exists` (already a fork of
    /// its source there), or `failed`.
    pub state: &'static str,
    pub url: Option<String>,
    pub private: Option<bool>,
    pub message: Option<String>,
}

impl Fork {
    /// Whether the destination holds the fork now.
    pub fn held(&self) -> bool {
        self.state == "forked" || self.state == "exists"
    }
}

type Refused = (&'static str, String);

/// Fork each of `a.names` from `a.from` into `a.to`.
pub async fn run(config_dir: &Path, a: &Args) -> Result<Vec<Fork>, Refused> {
    if a.from.is_empty() || a.to.is_empty() {
        return Err(("validation", "a fork needs the owner it is from and the organization it goes to".into()));
    }
    if a.from.eq_ignore_ascii_case(&a.to) {
        return Err(("validation", format!("{} cannot be forked into itself", a.from)));
    }
    let tok = token(config_dir, &a.to)?;
    let client = reqwest::Client::new();
    let mut out = Vec::with_capacity(a.names.len());
    for name in &a.names {
        out.push(one(&client, &tok, a, name).await);
    }
    Ok(out)
}

async fn one(client: &reqwest::Client, tok: &str, a: &Args, name: &str) -> Fork {
    let failed = |private: Option<bool>, message: String| Fork {
        name: name.to_string(), state: "failed", url: None, private, message: Some(message),
    };
    let call = |r: reqwest::RequestBuilder| {
        r.bearer_auth(tok)
            .header("User-Agent", "hyperforge")
            .header("Accept", "application/vnd.github+json")
            .send()
    };
    let root = api_root();
    let source = format!("{}/{name}", a.from);
    // The source: it must be there, and readable.
    let r = match call(client.get(format!("{root}/repos/{source}"))).await {
        Ok(r) => r,
        Err(e) => return failed(None, e.without_url().to_string()),
    };
    let status = r.status();
    let v: serde_json::Value = r.json().await.unwrap_or_default();
    if !status.is_success() {
        return failed(None, api_error(&format!("read {source}"), status, &v).1);
    }
    let private = v["private"].as_bool();
    // The destination: a fork of this source already, something else, or free.
    let r = match call(client.get(format!("{root}/repos/{}/{name}", a.to))).await {
        Ok(r) => r,
        Err(e) => return failed(private, e.without_url().to_string()),
    };
    let status = r.status();
    let d: serde_json::Value = r.json().await.unwrap_or_default();
    if status.is_success() {
        let of = d["source"]["full_name"].as_str().or_else(|| d["parent"]["full_name"].as_str()).unwrap_or("");
        let parent = d["parent"]["full_name"].as_str().unwrap_or("");
        if d["fork"].as_bool() == Some(true) && (of.eq_ignore_ascii_case(&source) || parent.eq_ignore_ascii_case(&source)) {
            return Fork { name: name.to_string(), state: "exists", url: d["html_url"].as_str().map(String::from), private, message: None };
        }
        return failed(private, format!("{}/{name} exists and is not a fork of {source}", a.to));
    }
    if status != reqwest::StatusCode::NOT_FOUND {
        return failed(private, api_error(&format!("read {}/{name}", a.to), status, &d).1);
    }
    if !a.execute {
        return Fork { name: name.to_string(), state: "planned", url: None, private, message: None };
    }
    let body = serde_json::json!({ "organization": a.to, "name": name, "default_branch_only": false });
    let r = match call(client.post(format!("{root}/repos/{source}/forks")).json(&body)).await {
        Ok(r) => r,
        Err(e) => return failed(private, e.without_url().to_string()),
    };
    let status = r.status();
    let f: serde_json::Value = r.json().await.unwrap_or_default();
    if !status.is_success() {
        return failed(private, api_error(&format!("fork {source}"), status, &f).1);
    }
    Fork { name: name.to_string(), state: "forked", url: f["html_url"].as_str().map(String::from), private, message: None }
}
