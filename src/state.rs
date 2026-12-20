use anyhow::{Context, Result, ensure};
use clap::ValueEnum;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    env,
    fs::{self, DirBuilder, File, OpenOptions},
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use tempfile::NamedTempFile;

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Tool {
    Nyxid,
    Codex,
    Claude,
    Agy,
}
impl Tool {
    pub const ALL: [Tool; 4] = [Self::Nyxid, Self::Codex, Self::Claude, Self::Agy];
    pub fn name(self) -> &'static str {
        match self {
            Self::Nyxid => "nyxid",
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Agy => "agy",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Nyxid => "NyxID",
            Self::Codex => "Codex",
            Self::Claude => "Claude Code",
            Self::Agy => "Google Antigravity",
        }
    }
    pub fn catalog(self) -> Result<&'static str> {
        Ok(match self {
            Self::Codex => "llm-openai",
            Self::Claude => "llm-anthropic",
            Self::Agy => "llm-google-ai",
            Self::Nyxid => anyhow::bail!("Select a model client"),
        })
    }
}
pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
pub fn mkdir(p: &Path) -> Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(p)?;
    Ok(())
}
pub fn read<T: DeserializeOwned>(p: &Path) -> Result<Option<T>> {
    match fs::read(p) {
        Ok(v) => Ok(Some(
            serde_json::from_slice(&v).with_context(|| format!("Could not read {}", p.display()))?,
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}
pub fn write<T: Serialize>(p: &Path, value: &T) -> Result<()> {
    let dir = p.parent().context("Missing parent directory")?;
    mkdir(dir)?;
    let mut tmp = NamedTempFile::new_in(dir)?;
    serde_json::to_writer_pretty(&mut tmp, value)?;
    tmp.write_all(b"\n")?;
    tmp.as_file().sync_all()?;
    tmp.persist(p)?;
    File::open(dir)?.sync_all()?;
    Ok(())
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Selection {
    #[serde(default)]
    pub pin_instance: bool,
    pub id: String,
    pub name: String,
    pub base: String,
    pub endpoint: String,
    pub model: String,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Revision {
    pub snapshot_id: String,
    pub created_at: u64,
    pub selection: Selection,
}
#[derive(Default, Serialize, Deserialize)]
pub struct Settings {
    pub current: Option<Revision>,
    pub history: Vec<Revision>,
    pub auto_update: bool,
}
impl Settings {
    // The file already stores selections newest first. The first match is
    // the last model used on this deployment, even after switching servers.
    pub fn for_deployment(self, base: &str) -> Self {
        let mut revisions = self.current.into_iter().chain(self.history)
            .filter(|r| r.selection.base == base);
        Self {
            current: revisions.next(),
            history: revisions.collect(),
            auto_update: self.auto_update,
        }
    }
}
#[derive(Clone)]
pub struct Store(pub PathBuf);
impl Store {
    pub fn open() -> Result<Self> {
        let root = match env::var_os("NYX_LLM_STATE_DIR") {
            Some(p) => PathBuf::from(p),
            None => {
                PathBuf::from(env::var_os("HOME").context("HOME is not set")?).join(".config/nyx-llm-cli")
            }
        };
        ensure!(root.is_absolute(), "The state directory must be an absolute path");
        let root = root.join("rust-v1");
        mkdir(&root)?;
        Ok(Self(root.canonicalize()?))
    }
    pub fn dir(&self, t: Tool) -> PathBuf {
        self.0.join(t.name())
    }
    fn lock_file(&self, t: Tool, name: &str) -> Result<File> {
        let dir = self.dir(t);
        mkdir(&dir)?;
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(dir.join(name))?;
        Ok(f)
    }
    pub fn lock(&self, t: Tool) -> Result<File> {
        let f = self.lock_file(t, "operation.lock")?;
        f.lock()?;
        Ok(f)
    }
    pub fn shared_lock(&self, t: Tool) -> Result<File> {
        let f = self.lock_file(t, "operation.lock")?;
        f.lock_shared()?;
        Ok(f)
    }
    fn settings_lock(&self, t: Tool) -> Result<File> {
        let f = self.lock_file(t, "settings.lock")?;
        f.lock()?;
        Ok(f)
    }
    fn settings_path(&self, t: Tool) -> PathBuf {
        self.dir(t).join("settings.json")
    }
    pub fn settings(&self, t: Tool) -> Result<Settings> {
        Ok(read(&self.settings_path(t))?.unwrap_or_default())
    }
    fn save(&self, t: Tool, s: &Settings) -> Result<()> {
        write(&self.settings_path(t), s)
    }
    pub fn select(&self, t: Tool, value: Selection) -> Result<()> {
        let _lock = self.settings_lock(t)?;
        let mut state = self.settings(t)?;
        self.save_selection(t, &mut state, value)
    }
    // Discovery can race an explicit choice in another terminal.
    pub fn select_initial(&self, t: Tool, value: Selection) -> Result<()> {
        let _lock = self.settings_lock(t)?;
        let mut state = self.settings(t)?;
        if let Some(saved) = state.current.iter().chain(&state.history)
            .find(|r| r.selection.base == value.base)
        {
            ensure!(saved.selection == value, "The model changed in another terminal. Restart to use it.");
            return Ok(());
        }
        self.save_selection(t, &mut state, value)
    }
    fn save_selection(&self, t: Tool, state: &mut Settings, value: Selection) -> Result<()> {
        if state.current.as_ref().is_some_and(|r| r.selection == value) {
            return Ok(());
        }
        let revision = state
            .history
            .iter()
            .find(|r| r.selection == value)
            .cloned()
            .unwrap_or_else(|| Revision {
                snapshot_id: format!("{:016x}", rand::random::<u64>()),
                created_at: now(),
                selection: value,
            });
        state
            .history
            .retain(|r| r.snapshot_id != revision.snapshot_id);
        if let Some(old) = state.current.replace(revision) {
            state.history.insert(0, old)
        }
        self.save(t, state)
    }
    pub fn restore(&self, t: Tool, base: &str, id: &str) -> Result<()> {
        let _lock = self.settings_lock(t)?;
        let mut s = self.settings(t)?;
        let index = s.history.iter().enumerate()
            .filter(|(_, r)| r.selection.base == base)
            .skip(usize::from(s.current.as_ref().is_none_or(|r| r.selection.base != base)))
            .find(|(_, r)| r.snapshot_id == id)
            .map(|(index, _)| index)
            .context("Configuration snapshot not found in this deployment's history")?;
        let selected = s.history.remove(index);
        if let Some(old) = s.current.replace(selected) {
            s.history.insert(0, old)
        }
        self.save(t, &s)
    }
    pub fn auto(&self, t: Tool, on: bool) -> Result<()> {
        let _lock = self.settings_lock(t)?;
        let mut s = self.settings(t)?;
        s.auto_update = on;
        self.save(t, &s)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn switching_is_reversible_and_idempotent() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store(dir.path().to_path_buf());
        let t = Tool::Codex;
        let first = Selection {
            pin_instance: false,
            id: "1".into(),
            name: "work".into(),
            base: "https://nyx.example".into(),
            endpoint: "https://nyx.example/a".into(),
            model: "a".into(),
        };
        store.select(t, first.clone())?;
        let id = store.settings(t)?.current.unwrap().snapshot_id;
        store.select_initial(t, first.clone())?;
        assert!(store.select_initial(t, Selection { model: "other".into(), ..first.clone() }).is_err());
        store.select(t, first.clone())?;
        assert!(store.settings(t)?.history.is_empty());
        store.select(
            t,
            Selection {
                model: "b".into(),
                ..first.clone()
            },
        )?;
        store.restore(t, &first.base, &id)?;
        let s = store.settings(t)?;
        assert_eq!(s.current.unwrap().selection, first);
        assert_eq!(s.history.len(), 1);
        Ok(())
    }

    #[test]
    fn running_client_does_not_block_settings_changes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store(dir.path().to_path_buf());
        let t = Tool::Claude;
        let running = store.shared_lock(t)?;
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || -> Result<()> {
            let mut value = Selection {
                pin_instance: true,
                id: "1".into(),
                name: "work".into(),
                base: "https://nyx.example".into(),
                endpoint: "https://nyx.example/a".into(),
                model: "first".into(),
            };
            store.select(t, value.clone())?;
            let id = store.settings(t)?.current.unwrap().snapshot_id;
            value.model = "second".into();
            store.select(t, value.clone())?;
            store.auto(t, true)?;
            store.restore(t, &value.base, &id)?;
            let state = store.settings(t)?;
            assert!(state.auto_update);
            assert_eq!(state.current.unwrap().snapshot_id, id);
            tx.send(())?;
            Ok(())
        });
        let switched = rx.recv_timeout(std::time::Duration::from_secs(5));
        drop(running);
        worker.join().unwrap()?;
        switched?;
        Ok(())
    }
}
