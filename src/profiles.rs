use crate::state::{Store, Tool, mkdir, read, write};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

fn config_location(tool: Tool) -> Result<(&'static str, &'static str, &'static str)> {
    Ok(match tool {
        Tool::Codex => ("CODEX_HOME", ".codex", "config.toml"),
        Tool::Claude => ("CLAUDE_CONFIG_DIR", ".claude", "settings.json"),
        Tool::Agy => ("AGY_CONFIG_DIR", ".gemini/antigravity-cli", "settings.json"),
        Tool::Nyxid => bail!("Choose Codex, Claude Code or Antigravity to manage settings"),
    })
}

pub(crate) fn global_config_dir(tool: Tool) -> Result<PathBuf> {
    let (variable, default_dir, _) = config_location(tool)?;
    let dir = match env::var_os(variable).filter(|v| !v.is_empty()) {
        Some(value) => {
            let path = PathBuf::from(value);
            match path.strip_prefix("~") {
                Ok(rest) => {
                    PathBuf::from(env::var_os("HOME").context("HOME is not set")?).join(rest)
                }
                Err(_) => path,
            }
        }
        None => PathBuf::from(env::var_os("HOME").context("HOME is not set")?).join(default_dir),
    };
    Ok(std::path::absolute(dir)?)
}

fn global_config(tool: Tool) -> Result<PathBuf> {
    let (_, _, filename) = config_location(tool)?;
    Ok(global_config_dir(tool)?.join(filename))
}

// Resolve existing dotfile links, including links in parent directories. Resolve
// missing path components against their nearest existing parent without creating it.
fn destination(path: &Path) -> Result<PathBuf> {
    match path.symlink_metadata() {
        Ok(_) => path.canonicalize().with_context(|| {
            format!(
                "Could not resolve {}. Check for a broken symlink",
                path.display()
            )
        }),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let parent = path.parent().context("Missing settings directory")?;
            Ok(destination(parent)?.join(path.file_name().context("Missing settings filename")?))
        }
        Err(e) => Err(e.into()),
    }
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct SettingsFile {
    mode: u32,
    bytes: Vec<u8>,
}

type Contents = Option<SettingsFile>;

fn capture(path: &Path) -> Result<Contents> {
    let mut file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("Could not open {}", path.display())),
    };
    let meta = file.metadata()?;
    ensure!(
        meta.is_file(),
        "Expected a regular settings file at {}",
        path.display()
    );
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let after = file.metadata()?;
    ensure!(
        bytes.len() as u64 == meta.len()
            && meta.ctime() == after.ctime()
            && meta.ctime_nsec() == after.ctime_nsec(),
        "Settings changed while reading {}. Retry to capture the current file",
        path.display()
    );
    Ok(Some(SettingsFile {
        mode: meta.permissions().mode() & 0o7777,
        bytes,
    }))
}

fn replace(path: &Path, desired: &Contents, verify: impl FnOnce() -> Result<()>) -> Result<()> {
    let parent = path.parent().context("Missing settings directory")?;
    match desired {
        Some(contents) => {
            ensure!(
                contents.mode <= 0o7777,
                "Invalid permissions in saved profile"
            );
            mkdir(parent)?;
            let mut temp = NamedTempFile::new_in(parent)?;
            temp.write_all(&contents.bytes)?;
            temp.as_file()
                .set_permissions(fs::Permissions::from_mode(contents.mode))?;
            temp.as_file().sync_all()?;
            verify()?;
            temp.persist(path)
                .with_context(|| format!("Could not replace {}", path.display()))?;
        }
        None => {
            verify()?;
            match fs::remove_file(path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
                result => result?,
            }
        }
    }
    File::open(parent)?.sync_all()?;
    Ok(())
}

fn profile_path(dir: &Path, name: &str) -> Result<PathBuf> {
    ensure!(
        !name.trim().is_empty()
            && name != "."
            && name != ".."
            && !name.contains(['/', '\\'])
            && !name.chars().any(char::is_control),
        "Enter a profile name without path separators or control characters"
    );
    Ok(dir.join(format!("{name}.json")))
}

fn load_profile(dir: &Path, name: &str) -> Result<Contents> {
    let path = profile_path(dir, name)?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
        .with_context(|| format!("Could not open profile '{name}'"))?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.permissions().mode() & 0o077 == 0,
        "Profile '{name}' must be a private regular file"
    );
    let contents: Contents = serde_json::from_reader(io::BufReader::new(file))
        .with_context(|| format!("Could not read profile '{name}'"))?;
    if let Some(saved) = &contents {
        ensure!(
            saved.mode <= 0o7777,
            "Invalid permissions in profile '{name}'"
        )
    }
    Ok(contents)
}

fn create_if_absent(dir: &Path, name: &str, contents: &Contents) -> Result<bool> {
    let path = profile_path(dir, name)?;
    let mut temp = NamedTempFile::new_in(dir)?;
    {
        let mut output = io::BufWriter::new(&mut temp);
        serde_json::to_writer(&mut output, contents)?;
        output.flush()?;
    }
    temp.as_file().sync_all()?;
    match temp.persist_noclobber(path) {
        Ok(_) => (),
        Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => {
            return Ok(false);
        }
        Err(e) => return Err(e.into()),
    }
    File::open(dir)?.sync_all()?;
    Ok(true)
}

fn create_profile(dir: &Path, name: &str, contents: &Contents) -> Result<()> {
    ensure!(
        create_if_absent(dir, name, contents)?,
        "Profile '{name}' already exists"
    );
    Ok(())
}

fn automatic_backup(dir: &Path, current: &Contents) -> Result<String> {
    let mut hash = Sha256::new();
    if let Some(old) = current {
        hash.update(old.mode.to_be_bytes());
        hash.update(&old.bytes);
    }
    let name = format!("before-{:x}", hash.finalize());
    if profile_path(dir, &name)?.try_exists()? || !create_if_absent(dir, &name, current)? {
        ensure!(
            load_profile(dir, &name)? == *current,
            "Conflicting automatic backup '{name}'"
        );
    }
    Ok(name)
}

fn imported_file(file: &Path) -> Result<Contents> {
    let path = file
        .canonicalize()
        .with_context(|| format!("Could not open {}", file.display()))?;
    Ok(Some(
        capture(&path)?.context("The settings file disappeared before import")?,
    ))
}

#[derive(Serialize, Deserialize)]
struct LastSwitch {
    path: Vec<u8>,
    profile: String,
    backup: String,
}

impl Store {
    fn profiles_dir(&self, tool: Tool) -> Result<PathBuf> {
        config_location(tool)?;
        let dir = self.dir(tool).join("profiles");
        ensure!(
            destination(&dir)? == dir,
            "The private profile directory contains a symlink"
        );
        mkdir(&dir)?;
        ensure!(
            dir.metadata()?.permissions().mode() & 0o077 == 0,
            "Restrict the permissions on {} to its owner",
            dir.display()
        );
        Ok(dir)
    }

    pub fn profiles(&self, tool: Tool) -> Result<Vec<String>> {
        let dir = self.profiles_dir(tool)?;
        let mut names = Vec::new();
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            if let Some(name) = entry
                .file_name()
                .to_str()
                .and_then(|s| s.strip_suffix(".json"))
            {
                ensure!(
                    entry.file_type()?.is_file(),
                    "Invalid profile file for '{name}'"
                );
                names.push(name.to_owned());
            }
        }
        names.sort();
        Ok(names)
    }

    pub fn backup_profile(&self, tool: Tool, name: &str) -> Result<()> {
        let dir = self.profiles_dir(tool)?;
        let path = destination(&global_config(tool)?)?;
        create_profile(&dir, name, &capture(&path)?)
    }

    pub fn import_profile(&self, tool: Tool, name: &str, file: &Path) -> Result<()> {
        let dir = self.profiles_dir(tool)?;
        create_profile(&dir, name, &imported_file(file)?)
    }

    pub fn snapshot_current(&self, tool: Tool) -> Result<Option<String>> {
        let path = destination(&global_config(tool)?)?;
        let current = capture(&path)?;
        if current.is_none() {
            return Ok(None);
        }
        let dir = self.profiles_dir(tool)?;
        Ok(Some(automatic_backup(&dir, &current)?))
    }

    pub fn import_from_path(&self, tool: Tool, file: &Path) -> Result<String> {
        let dir = self.profiles_dir(tool)?;
        let contents = imported_file(file)?;
        let stem = file.file_stem().unwrap_or_default().to_string_lossy();
        let mut base = String::new();
        for ch in stem.trim().chars() {
            if base.len() + ch.len_utf8() > 200 {
                break;
            }
            base.push(if ch.is_control() || ch == '\\' {
                '_'
            } else {
                ch
            });
        }
        if base.trim_matches('.').is_empty() {
            base = "Imported settings".into();
        }
        for index in 1_u64.. {
            let name = if index == 1 {
                base.clone()
            } else {
                format!("{base} ({index})")
            };
            let path = profile_path(&dir, &name)?;
            if (!path.try_exists()? && create_if_absent(&dir, &name, &contents)?)
                || load_profile(&dir, &name)? == contents
            {
                return Ok(name);
            }
        }
        bail!("No available name for this settings file")
    }

    pub fn profile_label(&self, tool: Tool, name: &str) -> Result<String> {
        let Some(digest) = name
            .strip_prefix("before-")
            .filter(|id| id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()))
        else {
            return Ok(name.to_owned());
        };
        let path = profile_path(&self.profiles_dir(tool)?, name)?;
        let stamp = path.metadata()?.mtime() as libc::time_t;
        let mut date = std::mem::MaybeUninit::<libc::tm>::uninit();
        // gmtime_r writes the calendar fields into caller-owned storage.
        let date = unsafe { libc::gmtime_r(&stamp, date.as_mut_ptr()).as_ref() }
            .context("Could not read the backup date")?;
        Ok(format!(
            "Backup {:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC · {}",
            date.tm_year + 1900,
            date.tm_mon + 1,
            date.tm_mday,
            date.tm_hour,
            date.tm_min,
            date.tm_sec,
            &digest[..6]
        ))
    }

    pub fn apply_profile(&self, tool: Tool, name: &str) -> Result<String> {
        self.apply_profile_to(tool, name, &global_config(tool)?)
    }

    fn apply_profile_to(&self, tool: Tool, name: &str, config: &Path) -> Result<String> {
        let dir = self.profiles_dir(tool)?;
        // A running private client holds the installation lock. Global switches
        // coordinate separately so users can switch while that process is open.
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(dir.join("switch.lock"))?;
        lock.lock()?;
        let selected = load_profile(&dir, name)?;
        let path = destination(config)?;
        let receipt = self.dir(tool).join("last-profile-switch.json");
        ensure!(
            !path.starts_with(&dir) && path != receipt,
            "The global settings path points into the private profile directory"
        );
        let current = capture(&path)?;
        if current == selected {
            if let Some(last) = read::<LastSwitch>(&receipt)?
                && last.path == path.as_os_str().as_encoded_bytes()
                && last.profile == name
            {
                // A caller that lost the response after applying the file gets its original undo name.
                load_profile(&dir, &last.backup)?;
                return Ok(last.backup);
            }
            return Ok(name.to_owned());
        }
        ensure!(
            selected.is_some() || !config.symlink_metadata().is_ok_and(|m| m.is_symlink()),
            "Applying an absent file would leave a broken settings symlink at {}",
            config.display()
        );
        let backup = automatic_backup(&dir, &current)?;
        write(
            &receipt,
            &LastSwitch {
                path: path.as_os_str().as_encoded_bytes().to_vec(),
                profile: name.to_owned(),
                backup: backup.clone(),
            },
        )?;
        replace(&path, &selected, || {
            ensure!(
                destination(config)? == path && capture(&path)? == current,
                "The global settings changed during the switch. Retry to back up the new contents"
            );
            Ok(())
        })?;
        Ok(backup)
    }

    pub fn stage_profile(&self, tool: Tool, name: &str, destination_home: &Path) -> Result<()> {
        let (_, subdir, filename) = config_location(tool)?;
        let dir = self.profiles_dir(tool)?;
        let selected = load_profile(&dir, name)?;
        let home = destination_home
            .canonicalize()
            .context("Could not resolve the temporary home")?;
        let local = home.join(subdir).join(filename);
        ensure!(
            destination(&local)? == local,
            "The temporary settings path contains a symlink"
        );
        if let Ok(global) = global_config(tool).and_then(|p| destination(&p)) {
            ensure!(
                local != global,
                "Use a separate temporary home to stage a profile"
            );
        }
        replace(&local, &selected, || Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn selected_files_get_stable_names_and_existing_backups_are_reused() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        let store = Store(root.join("state"));
        let file = root.join("Work settings.toml");
        fs::write(&file, "model='first'")?;
        assert_eq!(store.import_from_path(Tool::Codex, &file)?, "Work settings");
        assert_eq!(store.import_from_path(Tool::Codex, &file)?, "Work settings");
        fs::write(&file, "model='second'")?;
        assert_eq!(
            store.import_from_path(Tool::Codex, &file)?,
            "Work settings (2)"
        );
        let dir = store.profiles_dir(Tool::Codex)?;
        assert_eq!(
            load_profile(&dir, "Work settings")?.unwrap().bytes,
            b"model='first'"
        );
        let current = capture(&file)?;
        let snapshots = std::thread::scope(|scope| {
            let first = scope.spawn(|| automatic_backup(&dir, &current));
            let second = scope.spawn(|| automatic_backup(&dir, &current));
            Ok::<_, anyhow::Error>([first.join().unwrap()?, second.join().unwrap()?])
        })?;
        assert_eq!(snapshots[0], snapshots[1]);
        assert_eq!(load_profile(&dir, &snapshots[0])?, current);
        assert!(
            store
                .profile_label(Tool::Codex, &snapshots[0])?
                .starts_with("Backup ")
        );
        Ok(())
    }

    #[test]
    fn switch_preserves_raw_bytes_mode_and_symlink_and_reuses_undo_after_retry() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        let store = Store(root.join("state"));
        let config = root.join("config.toml");
        let managed = root.join("dotfile");
        let import = root.join("new");
        fs::write(&managed, b"# local\r\n\xff")?;
        fs::set_permissions(&managed, fs::Permissions::from_mode(0o640))?;
        symlink("dotfile", &config)?;
        fs::write(&import, b"# alternate\n")?;
        fs::set_permissions(&import, fs::Permissions::from_mode(0o600))?;
        store.import_profile(Tool::Codex, "work", &import)?;
        let backup = store.apply_profile_to(Tool::Codex, "work", &config)?;
        assert_eq!(fs::read_link(&config)?, Path::new("dotfile"));
        assert_eq!(fs::read(&managed)?, b"# alternate\n");
        assert_eq!(managed.metadata()?.permissions().mode() & 0o777, 0o600);
        assert_eq!(
            store.apply_profile_to(Tool::Codex, "work", &config)?,
            backup
        );
        store.apply_profile_to(Tool::Codex, &backup, &config)?;
        assert_eq!(fs::read(&managed)?, b"# local\r\n\xff");
        assert_eq!(managed.metadata()?.permissions().mode() & 0o777, 0o640);
        assert_eq!(fs::read_link(&config)?, Path::new("dotfile"));
        let archived = profile_path(&store.profiles_dir(Tool::Codex)?, &backup)?;
        assert_eq!(archived.metadata()?.permissions().mode() & 0o777, 0o600);
        Ok(())
    }

    #[test]
    fn missing_and_empty_are_distinct_and_nested_paths_are_created_on_apply() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        let store = Store(root.join("state"));
        let dir = store.profiles_dir(Tool::Claude)?;
        let config = root.join("settings/config.json");
        create_profile(&dir, "missing", &None)?;
        let empty = Some(SettingsFile {
            bytes: Vec::new(),
            mode: 0o644,
        });
        create_profile(&dir, "empty", &empty)?;
        let original = store.apply_profile_to(Tool::Claude, "empty", &config)?;
        assert_eq!(capture(&config)?, empty);
        store.apply_profile_to(Tool::Claude, &original, &config)?;
        assert!(!config.try_exists()?);
        symlink(root.join("unknown"), &config)?;
        assert!(
            store
                .apply_profile_to(Tool::Claude, "empty", &config)
                .is_err()
        );
        assert!(config.symlink_metadata()?.is_symlink());
        Ok(())
    }

    #[test]
    fn staging_never_follows_a_link_and_leaves_auth_files_alone() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        let store = Store(root.join("state"));
        let external = root.join("global");
        let sandbox = root.join("temp-home");
        mkdir(&external)?;
        mkdir(&sandbox)?;
        let source = external.join("settings.json");
        let auth = external.join(".credentials.json");
        fs::write(&source, b"settings")?;
        fs::write(&auth, b"account")?;
        store.import_profile(Tool::Claude, "saved", &source)?;
        assert!(store.import_profile(Tool::Claude, "saved", &auth).is_err());
        assert!(
            store
                .import_profile(Tool::Claude, "../escape", &source)
                .is_err()
        );
        fs::write(&source, b"active global")?;
        symlink(&external, sandbox.join(".claude"))?;
        assert!(
            store
                .stage_profile(Tool::Claude, "saved", &sandbox)
                .is_err()
        );
        fs::remove_file(sandbox.join(".claude"))?;
        store.stage_profile(Tool::Claude, "saved", &sandbox)?;
        assert_eq!(
            fs::read(sandbox.join(".claude/settings.json"))?,
            b"settings"
        );
        assert_eq!(fs::read(&source)?, b"active global");
        assert_eq!(fs::read(auth)?, b"account");
        assert!(!sandbox.join(".claude/.credentials.json").exists());
        assert_eq!(store.profiles(Tool::Claude)?, vec!["saved"]);
        Ok(())
    }

    #[test]
    fn concurrent_switches_capture_the_actual_predecessor() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        let store = Store(root.join("state"));
        let config = root.join("config");
        fs::write(&config, b"original")?;
        for name in ["one", "two"] {
            let source = root.join(name);
            fs::write(&source, name)?;
            store.import_profile(Tool::Agy, name, &source)?;
        }
        let undo = std::thread::scope(|scope| {
            let one = scope.spawn(|| store.apply_profile_to(Tool::Agy, "one", &config));
            let two = scope.spawn(|| store.apply_profile_to(Tool::Agy, "two", &config));
            Ok::<_, anyhow::Error>([one.join().unwrap()?, two.join().unwrap()?])
        })?;
        let final_config = fs::read(&config)?;
        let dir = store.profiles_dir(Tool::Agy)?;
        let mut values = undo
            .iter()
            .map(|name| load_profile(&dir, name).map(|s| s.unwrap().bytes))
            .collect::<Result<Vec<_>>>()?;
        values.push(final_config);
        values.sort();
        assert_eq!(
            values,
            vec![b"one".to_vec(), b"original".to_vec(), b"two".to_vec()]
        );
        Ok(())
    }
}
