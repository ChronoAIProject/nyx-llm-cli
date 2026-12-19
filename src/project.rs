use anyhow::{Context, Result, ensure};
use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Command,
};
use url::Url;

#[derive(Clone)]
pub struct Project {
    pub directory: PathBuf,
    pub repository: Option<String>,
}

// Git accepts remote helpers and local paths too. Only offer network clones
// through the user's normal HTTPS credential helper or SSH configuration.
pub fn repository_name(address: &str) -> Result<&str> {
    const HELP: &str = "Use https://host/owner/repo.git, ssh://git@host/owner/repo or git@host:owner/repo without passwords or tokens";
    ensure!(
        !address.chars().any(|c| c.is_control() || c.is_whitespace())
            && !address.contains(['?', '#', '\\']),
        HELP
    );
    let path = if let Some(scp) = address.strip_prefix("git@") {
        let (host, path) = scp.split_once(':').context(HELP)?;
        ensure!(
            !host.is_empty()
                && !host.starts_with('-')
                && host
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c)),
            HELP
        );
        path
    } else {
        let url = Url::parse(address).context(HELP)?;
        let (_, rest) = address.split_once("://").context(HELP)?;
        let (authority, path) = rest.split_once('/').context(HELP)?;
        ensure!(
            matches!(url.scheme(), "https" | "ssh")
                && !authority.is_empty()
                && !authority.starts_with('-')
                && url.host_str().is_some_and(|h| !h.starts_with('-'))
                && url.password().is_none()
                && !url.username().starts_with('-')
                && (url.scheme() == "ssh" || !authority.contains('@')),
            HELP
        );
        path
    };
    let name = path.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    let name = name.strip_suffix(".git").unwrap_or(name);
    ensure!(!matches!(name, "" | "." | ".."), HELP);
    Ok(name)
}

impl Project {
    pub fn prepare(&self, run: impl FnOnce(&mut Command) -> Result<i32>) -> Result<&Path> {
        let dir = &self.directory;
        let Some(address) = &self.repository else {
            ensure!(dir.is_dir(), "Choose an existing folder: {}", dir.display());
            return Ok(dir);
        };
        repository_name(address)?;
        fs::create_dir(dir)
            .with_context(|| format!("Choose a new folder. Could not create {}", dir.display()))?;
        let created = fs::symlink_metadata(dir)?;
        let mut git = Command::new("git");
        git.args(["clone", "--", address, "."])
            .current_dir(dir)
            .env_remove("NYXID_TOKEN")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env("GIT_ALLOW_PROTOCOL", "https:ssh");
        let result = run(&mut git).context("Could not start Git. Check that git is on PATH");
        let same_dir = fs::symlink_metadata(dir)
            .is_ok_and(|m| m.is_dir() && m.dev() == created.dev() && m.ino() == created.ino());
        ensure!(same_dir, "The project folder changed during cloning");
        if !matches!(result, Ok(0)) {
            // Never delete a partial checkout or anything added during the clone.
            let _ = fs::remove_dir(dir);
            anyhow::bail!(
                "Git clone failed (exit {}). Check access and the destination folder",
                result?
            );
        }
        Ok(dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_network_repositories_without_embedded_secrets() {
        for address in [
            "git@host:org/demo.git",
            "ssh://git@host:2200/org/demo",
            "https://host/org/demo.git/",
        ] {
            assert_eq!(repository_name(address).unwrap(), "demo");
        }
        for address in [
            "",
            "--upload-pack=x",
            "git@-x:a",
            "ext::cmd",
            "file:///tmp/project",
            "https://secret@host/repo",
            "https://host/repo?token=x",
            "git@host:..",
            "ssh://git:pass@host/x",
            "https://host/\nx",
        ] {
            assert!(repository_name(address).is_err(), "{address}");
        }
    }

    #[test]
    fn clone_never_reuses_an_existing_target_or_removes_partial_work() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let project = Project {
            directory: tmp.path().join("new folder"),
            repository: Some("git@host:org/demo.git".into()),
        };
        let dir = &project.directory;
        fs::create_dir(dir)?;
        assert!(project.prepare(|_| panic!("unexpected clone")).is_err());
        fs::remove_dir(dir)?;
        assert!(project.prepare(|_| Ok(128)).is_err());
        assert!(!dir.exists());
        assert!(
            project
                .prepare(|cmd| {
                    assert_eq!(cmd.get_current_dir(), Some(dir.as_path()));
                    assert_eq!(
                        cmd.get_args().collect::<Vec<_>>(),
                        ["clone", "--", "git@host:org/demo.git", "."]
                    );
                    fs::write(dir.join("partial"), b"keep")?;
                    Ok(130)
                })
                .is_err()
        );
        assert_eq!(fs::read(dir.join("partial"))?, b"keep");
        Ok(())
    }
}
