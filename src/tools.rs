use crate::state::{Store, Tool, mkdir, now, read, write};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    env, fs,
    os::unix::fs::{MetadataExt, symlink},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use tempfile::Builder;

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
            env::var_os("PATH")
                .unwrap_or_else(|| "/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin".into()),
        )
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("XDG_STATE_HOME", home.join(".local/state"));
    Ok(cmd)
}
pub struct Installations {
    executable: Option<PathBuf>,
    on_path: bool,
    receipt_matches: bool,
}

impl Installations {
    pub fn available(&self) -> bool {
        self.executable.is_some()
    }

    pub fn can_update(&self) -> bool {
        self.receipt_matches
    }

    pub fn status(&self) -> &'static str {
        if self.on_path {
            "Installed"
        } else if self.available() {
            "User installation"
        } else {
            "Not installed"
        }
    }

    pub fn locations(&self) -> impl Iterator<Item = String> + '_ {
        let label = if self.on_path { "PATH" } else { "User bin" };
        self.executable
            .iter()
            .map(move |p| format!("{label}  {}", p.to_string_lossy().escape_debug()))
    }
}

fn executable(path: &Path) -> bool {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let Ok(name) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    path.is_file() && unsafe { libc::access(name.as_ptr(), libc::X_OK) } == 0
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    path: PathBuf,
    device: u64,
    inode: u64,
    ctime: (i64, i64),
    installed_at: u64,
}

impl Receipt {
    fn for_file(path: &Path) -> Result<Self> {
        let path = path.canonicalize()?;
        let info = fs::metadata(&path)?;
        Ok(Self {
            path,
            device: info.dev(),
            inode: info.ino(),
            ctime: (info.ctime(), info.ctime_nsec()),
            installed_at: now(),
        })
    }

    fn matches(&self, path: &Path) -> bool {
        Self::for_file(path).is_ok_and(|other| {
            self.path == other.path
                && self.device == other.device
                && self.inode == other.inode
                && self.ctime == other.ctime
        })
    }
}

fn user_home() -> Result<PathBuf> {
    let home = PathBuf::from(env::var_os("HOME").context("HOME is missing")?);
    ensure!(home.is_absolute(), "HOME must be an absolute path");
    Ok(home)
}

fn user_bin(tool: Tool) -> Result<PathBuf> {
    Ok(user_home()?.join(".local/bin").join(tool.name()))
}

impl Store {
    fn resolve(&self, tool: Tool) -> (Option<PathBuf>, bool) {
        let retired = self.dir(tool).join("versions");
        let usable = |path: &Path| {
            executable(path) && path.canonicalize().is_ok_and(|p| !p.starts_with(&retired))
        };
        let on_path = env::var_os("PATH").and_then(|dirs| {
            env::split_paths(&dirs)
                .filter_map(|dir| std::path::absolute(dir.join(tool.name())).ok())
                .find(|path| usable(path))
        });
        if on_path.is_some() {
            return (on_path, true);
        }
        (user_bin(tool).ok().filter(|p| usable(p)), false)
    }

    fn receipt(&self, tool: Tool) -> Result<Option<Receipt>> {
        read(&self.dir(tool).join("user-install.json"))
    }

    pub fn installations(&self, tool: Tool) -> Installations {
        let (executable, on_path) = self.resolve(tool);
        let receipt_matches = executable.as_ref().is_some_and(|path| {
            user_bin(tool).is_ok_and(|p| p == *path)
                && self
                    .receipt(tool)
                    .ok()
                    .flatten()
                    .is_some_and(|r| r.matches(path))
        });
        Installations {
            executable,
            on_path,
            receipt_matches,
        }
    }

    pub fn binary(&self, tool: Tool) -> Result<PathBuf> {
        self.resolve(tool)
            .0
            .with_context(|| format!("Install {} first", tool.label()))
    }

    pub fn install(&self, tool: Tool, update: bool) -> Result<()> {
        let _lock = self.lock(tool)?;
        let current = self.installations(tool);
        if current.available() {
            if !update {
                return Ok(());
            }
            ensure!(
                current.can_update(),
                "Update {} with the installer or package manager that provided {}",
                tool.label(),
                current.executable.unwrap().display()
            );
        }
        self.install_locked(tool)
    }

    fn due(&self, tool: Tool) -> Result<bool> {
        Ok(self.settings(tool)?.auto_update
            && self.receipt(tool)?.is_some_and(|r| {
                now().saturating_sub(r.installed_at) >= 86400
                    && user_bin(tool).ok().is_some_and(|target| {
                        self.resolve(tool).0.as_ref() == Some(&target) && r.matches(&target)
                    })
            }))
    }

    pub fn update_due(&self, tool: Tool) -> Result<()> {
        if !self.due(tool)? {
            return Ok(());
        }
        let _lock = self.lock(tool)?;
        if self.due(tool)?
            && let Err(e) = self.install_locked(tool)
        {
            eprintln!(
                "Could not update {}: {e:#}. Continuing with the installed version.",
                tool.label()
            );
        }
        Ok(())
    }

    fn install_locked(&self, tool: Tool) -> Result<()> {
        let target = user_bin(tool)?;
        let previous = self.receipt(tool)?;
        let before = match fs::symlink_metadata(&target) {
            Ok(info) => {
                ensure!(
                    previous.as_ref().is_some_and(|r| r.matches(&target)),
                    "Existing file at {} belongs to another installation",
                    target.display()
                );
                Some(info)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        let bin_dir = target.parent().context("Missing user bin directory")?;
        mkdir(bin_dir)?;
        // Keep installer shell/profile setup temporary. Only the verified executable
        // and packages needed by its upstream distribution go into shared locations.
        let stage = Builder::new().prefix(".nyx-install-").tempdir_in(bin_dir)?;
        let home = stage.path();
        let (url, shell) = match tool {
            Tool::Nyxid => (
                "https://raw.githubusercontent.com/ChronoAIProject/NyxID/v0.78.0/skills/nyxid/scripts/install.sh",
                "bash",
            ),
            Tool::Codex => ("https://chatgpt.com/codex/install.sh", "sh"),
            Tool::Claude => ("https://claude.ai/install.sh", "bash"),
            Tool::Agy => ("https://antigravity.google/cli/install.sh", "bash"),
        };
        let script = home.join("install.sh");
        let status = isolated("curl", home)?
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
            .arg(&script)
            .arg(url)
            .current_dir(home)
            .status()?;
        ensure!(
            status.success(),
            "Failed to download the {} installer ({status})",
            tool.label()
        );

        let mut installer = isolated(shell, home)?;
        let real_home = user_home()?;
        match tool {
            // Codex needs its package's sibling resource binaries and NyxID uses
            // its versioned distribution. Let their installers own those layouts.
            Tool::Codex => {
                installer.env(
                    "CODEX_HOME",
                    env::var_os("CODEX_HOME")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| real_home.join(".codex")),
                );
            }
            Tool::Nyxid => {
                installer.env(
                    "NYXID_INSTALL_ROOT",
                    real_home.join(".local/share/nyxid/versions"),
                );
            }
            Tool::Claude | Tool::Agy => {}
        }
        // Installers print shell setup advice containing the temporary staging
        // directory. Present the final user path on success and keep diagnostics
        // for a failed installation.
        let output = installer
            .arg(&script)
            .env("CODEX_NON_INTERACTIVE", "1")
            .env("CI", "1")
            .current_dir(home)
            .stdin(Stdio::null())
            .output()?;
        ensure!(
            output.status.success(),
            "Failed to install {} ({}): {}{}",
            tool.label(),
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );

        let candidate = home.join(".local/bin").join(tool.name());
        ensure!(
            executable(&candidate),
            "The installer did not produce {}",
            candidate.display()
        );
        let status = isolated(&candidate, home)?
            .arg("--version")
            .current_dir(home)
            .stdin(Stdio::null())
            .status()?;
        ensure!(status.success(), "The new version could not start");

        let publish = home.join("publish");
        let actual = candidate.canonicalize()?;
        if actual.starts_with(home) {
            fs::rename(actual, &publish)?;
        } else {
            // These official installers link to the user's versioned packages.
            // Preserve an upstream 'current' link so vendor updates take effect.
            let link = fs::read_link(&candidate)?;
            symlink(if link.is_absolute() { link } else { actual }, &publish)?;
        }
        if let Some(before) = before {
            // A vendor may have updated its own backing package. Compare the
            // visible entry itself before replacing it, including symlinks.
            let after = target.symlink_metadata()?;
            ensure!(
                (
                    before.dev(),
                    before.ino(),
                    before.ctime(),
                    before.ctime_nsec()
                ) == (after.dev(), after.ino(), after.ctime(), after.ctime_nsec()),
                "Installation changed during update at {}",
                target.display()
            );
            fs::rename(&publish, &target)?;
        } else if publish.is_symlink() {
            symlink(fs::read_link(&publish)?, &target)?;
        } else if let Err(e) = fs::hard_link(&publish, &target) {
            bail!(
                "Could not activate {} at {}: {e}",
                tool.label(),
                target.display()
            );
        }
        // Removing the staging hard link can change the final inode's ctime.
        drop(stage);
        write(
            &self.dir(tool).join("user-install.json"),
            &Receipt::for_file(&target)?,
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn user_install_receipt_rejects_replacement_from_another_channel() -> Result<()> {
        let home = tempfile::tempdir()?;
        let path = home.path().join("codex");
        fs::write(&path, "first")?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
        let receipt = Receipt::for_file(&path)?;
        assert!(executable(&path));
        assert!(receipt.matches(&path));
        let other = home.path().join("replacement");
        fs::write(&other, "other")?;
        fs::rename(&other, &path)?;
        assert!(!executable(&path));
        assert!(!receipt.matches(&path));
        Ok(())
    }

    #[test]
    fn isolated_commands_preserve_path_for_external_tool_dependencies() -> Result<()> {
        let home = tempfile::tempdir()?;
        let command = isolated("mock-vendor", home.path())?;
        let envs: std::collections::HashMap<_, _> = command.get_envs().collect();
        assert_eq!(
            envs[std::ffi::OsStr::new("HOME")],
            Some(home.path().as_os_str())
        );
        assert_eq!(
            envs[std::ffi::OsStr::new("PATH")],
            env::var_os("PATH").as_deref()
        );
        assert!(!envs.contains_key(std::ffi::OsStr::new("NYXID_TOKEN")));
        assert!(!envs.contains_key(std::ffi::OsStr::new("CODEX_HOME")));
        Ok(())
    }
}
