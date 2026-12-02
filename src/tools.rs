use crate::state::{Store, Tool, mkdir};
use anyhow::{Context, Result, ensure};
use std::{
    env, fs, io,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use tempfile::{Builder, NamedTempFile};

pub fn isolated(program: impl AsRef<std::ffi::OsStr>, home: &Path) -> Result<Command> {
    mkdir(home)?;
    let mut cmd = Command::new(program);
    cmd.env_clear();
    for name in [
        "TERM",
        "COLORTERM",
        "LANG",
        "LC_ALL",
        "LC_CTYPE",
        "HTTPS_PROXY",
        "HTTP_PROXY",
        "NO_PROXY",
        "https_proxy",
        "http_proxy",
        "no_proxy",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "NYXID_CA_CERT",
    ] {
        if let Some(v) = env::var_os(name) {
            cmd.env(name, v);
        }
    }
    cmd.env("HOME", home)
        .env("SHELL", "/bin/bash")
        .env(
            "PATH",
            format!(
                "{}/.local/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin",
                home.display()
            ),
        )
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("XDG_STATE_HOME", home.join(".local/state"));
    Ok(cmd)
}
pub struct Installations {
    pub managed: Option<PathBuf>,
    on_path: Option<PathBuf>,
}

impl Installations {
    pub fn status(&self) -> &'static str {
        match (&self.on_path, &self.managed) {
            (Some(_), Some(_)) => "On PATH and managed",
            (Some(_), None) => "On PATH",
            (None, Some(_)) => "Managed",
            (None, None) => "Not installed",
        }
    }

    pub fn locations(&self) -> impl Iterator<Item = String> + '_ {
        [("PATH", &self.on_path), ("Managed", &self.managed)]
            .into_iter()
            .filter_map(|(label, path)| {
                path.as_ref()
                    .map(|p| format!("{label}  {}", p.to_string_lossy().escape_debug()))
            })
    }
}

fn path_binary(tool: Tool) -> Option<PathBuf> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};

    env::split_paths(&env::var_os("PATH")?).find_map(|dir| {
        let path = std::path::absolute(dir.join(tool.name())).ok()?;
        if !path.is_file() {
            return None;
        }
        let name = CString::new(path.as_os_str().as_bytes()).ok()?;
        // POSIX access follows symlinks and checks this user's execute permission.
        (unsafe { libc::access(name.as_ptr(), libc::X_OK) } == 0).then_some(path)
    })
}

impl Store {
    pub fn installations(&self, tool: Tool) -> Installations {
        Installations {
            managed: self.binary(tool).ok(),
            on_path: path_binary(tool),
        }
    }

    pub fn binary(&self, t: Tool) -> Result<PathBuf> {
        let root = self.dir(t).join("versions");
        let build = root
            .join("active")
            .canonicalize()
            .with_context(|| format!("Install {} first", t.label()))?;
        ensure!(
            build.parent() == Some(root.as_path()),
            "Invalid tool installation directory"
        );
        for bin in [".local/bin", "bin", ".cargo/bin"] {
            let path = build.join(bin).join(t.name());
            if let Ok(p) = path.canonicalize()
                && p.starts_with(&build)
                && p.is_file()
                && p.metadata()?.permissions().mode() & 0o111 != 0
            {
                return Ok(p);
            }
        }
        anyhow::bail!("No executable found in the {} installation", t.label())
    }
    pub fn install(&self, t: Tool, update: bool) -> Result<()> {
        let _lock = self.lock(t)?;
        if !update && self.binary(t).is_ok() {
            return Ok(());
        }
        self.install_locked(t)
    }
    fn due(&self, t: Tool) -> Result<bool> {
        if !self.settings(t)?.auto_update {
            return Ok(false);
        }
        match fs::symlink_metadata(self.dir(t).join("versions/active")) {
            Ok(link) => Ok(link.modified()?.elapsed().unwrap_or_default().as_secs() >= 86400),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(true),
            Err(error) => Err(error.into()),
        }
    }
    pub fn update_due(&self, t: Tool) -> Result<()> {
        if !self.due(t)? {
            return Ok(());
        }
        let _lock = self.lock(t)?;
        if self.due(t)? {
            self.install_locked(t)?
        }
        Ok(())
    }
    fn install_locked(&self, t: Tool) -> Result<()> {
        let root = self.dir(t).join("versions");
        mkdir(&root)?;
        let stage = Builder::new().prefix("release-").tempdir_in(&root)?;
        let home = stage.path();
        let (url, shell) = match t {
            Tool::Nyxid => (
                "https://raw.githubusercontent.com/ChronoAIProject/NyxID/v0.78.0/skills/nyxid/scripts/install.sh",
                "bash",
            ),
            Tool::Codex => ("https://chatgpt.com/codex/install.sh", "sh"),
            Tool::Claude => ("https://claude.ai/install.sh", "bash"),
            Tool::Agy => ("https://antigravity.google/cli/install.sh", "bash"),
        };
        let mut script = NamedTempFile::new_in(home)?;
        let mut download = isolated("curl", home)?;
        let status = download
            .args([
                "--fail",
                "--show-error",
                "--silent",
                "--location",
                "--proto",
                "=https",
                "--proto-redir",
                "=https",
                "--connect-timeout",
                "20",
                "--max-time",
                "180",
                "--output",
            ])
            .arg(script.path())
            .arg(url)
            .current_dir(home)
            .status()?;
        ensure!(
            status.success(),
            "Could not download the {} installer ({status})",
            t.label()
        );
        io::Write::flush(&mut script)?;
        let status = isolated(shell, home)?
            .arg(script.path())
            .env("CODEX_NON_INTERACTIVE", "1")
            .env("CI", "1")
            .current_dir(home)
            .stdin(Stdio::null())
            .status()?;
        ensure!(
            status.success(),
            "Could not install {} ({status})",
            t.label()
        );
        drop(script);
        let candidate = [".local/bin", "bin", ".cargo/bin"]
            .iter()
            .find_map(|d| {
                let path = fs::canonicalize(home.join(d).join(t.name())).ok()?;
                (path.starts_with(home) && path.is_file()).then_some(path)
            })
            .context(
                "The official installer did not create an executable in the application directory",
            )?;
        ensure!(
            isolated(&candidate, home)?
                .arg("--version")
                .current_dir(home)
                .stdin(Stdio::null())
                .status()?
                .success(),
            "The new version could not start"
        );
        let temp_link = home.join(".activate");
        symlink(home.file_name().unwrap(), &temp_link)?;
        let previous = root.join("active").canonicalize().ok();
        fs::rename(&temp_link, root.join("active"))?;
        let _ = stage.keep();
        fs::File::open(&root)?.sync_all()?;
        // A launch holds a shared lock for the lifetime of its process.
        if let Some(old) = previous
            && old.parent() == Some(root.as_path())
            && old
                .file_name()
                .is_some_and(|p| p.to_string_lossy().starts_with("release-"))
        {
            fs::remove_dir_all(old)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_release_cannot_resolve_to_an_external_executable() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let store = Store(directory.path().join("state"));
        let versions = store.dir(Tool::Codex).join("versions");
        let release = versions.join("release-test");
        let bin = release.join("bin/codex");
        mkdir(bin.parent().unwrap())?;
        let external = directory.path().join("production-codex");
        fs::write(&external, b"production")?;
        fs::set_permissions(&external, fs::Permissions::from_mode(0o700))?;
        symlink(&external, &bin)?;
        symlink("release-test", versions.join("active"))?;
        assert!(store.binary(Tool::Codex).is_err());
        assert_eq!(fs::read(&external)?, b"production");
        Ok(())
    }

    #[test]
    fn installer_environment_and_update_policy_are_private() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let store = Store(directory.path().join("state"));
        let tool = Tool::Claude;
        let generation = store.dir(tool).join("versions/release-test");
        let command = isolated("unused-mock", &generation)?;
        let vars: std::collections::HashMap<_, _> = command
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_str()?, v?.to_owned())))
            .collect();
        assert_eq!(vars["HOME"], generation.as_os_str());
        assert!(!vars.contains_key("NYXID_TOKEN"));
        assert!(!vars.contains_key("CODEX_HOME"));
        assert!(!store.due(tool)?);
        store.auto(tool, true)?;
        assert!(store.due(tool)?);
        symlink("release-test", generation.parent().unwrap().join("active"))?;
        assert!(!store.due(tool)?);
        Ok(())
    }
}
