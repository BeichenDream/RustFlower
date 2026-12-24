use std::cmp::Reverse;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use tempfile::NamedTempFile;

use crate::DecompError;

use super::model::Result;

const MANIFEST_VERSION: u32 = 1;
pub(super) const DEFAULT_WORKSPACE_LIMIT: usize = 5;

#[derive(Serialize, Deserialize)]
struct Manifest<N, J> {
  version: u32,
  name: N,
  last_opened_ms: u64,
  next_jar: usize,
  jars: J,
}

#[derive(Serialize, Deserialize)]
pub struct WorkspaceInfo {
  pub(super) name: String,
  pub(super) last_opened_ms: u64,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "search-mcp", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ListWorkspaces {
  /// Maximum number of workspaces to return, most recently opened first. Defaults to 5.
  #[serde(default = "default_workspace_limit")]
  pub(super) limit: usize,
}

fn default_workspace_limit() -> usize {
  DEFAULT_WORKSPACE_LIMIT
}

#[derive(Deserialize)]
#[cfg_attr(feature = "search-mcp", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct WorkspaceName {
  /// Required workspace name.
  /// Names are case-sensitive and can contain spaces. Pass a name such as "backend", not a filesystem path.
  pub(super) name: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum WorkspaceOpen {
  OpenOrCreate,
  Create,
}

pub(super) struct Workspace {
  root: PathBuf,
  pub(super) name: String,
  last_opened_ms: u64,
  _lock: File,
}

impl Workspace {
  pub(super) fn name(value: &str) -> Result<&str> {
    let name = value.trim();
    if name.is_empty() || name.chars().any(|ch| ch.is_control() || matches!(ch, '/' | '\\' | ':')) || matches!(name, "." | "..") {
      return Err(DecompError::illegal_argument("expected a nonempty workspace name, without path separators or control characters").into());
    }
    Ok(name)
  }

  pub(super) fn already_exists(name: &str) -> DecompError {
    DecompError::illegal_argument(format!("workspace {name:?} already exists"))
  }

  pub(super) fn open(name: &str, mode: WorkspaceOpen) -> Result<(Self, usize, IndexMap<usize, PathBuf>)> {
    // Give names portable paths even when they contain spaces, Unicode or Windows reserved names.
    let [current, legacy] = workspace_roots()?;
    let key = workspace_key(name);
    let mut root = current.join(&key);
    // Reuse the original manifest and lock when an older client has this workspace.
    if !root.join("workspace.json").try_exists()? {
      let existing = legacy.join(key);
      if existing.join("workspace.json").try_exists()? {
        root = existing;
      }
    }
    fs::create_dir_all(&root)?;
    let lock = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(root.join("workspace.lock"))?;
    lock.try_lock().map_err(|error| DecompError::io(format!("cannot lock search workspace {name:?}: {error}")))?;
    let workspace = Self { root, name: name.into(), last_opened_ms: 0, _lock: lock };
    let Some(file) = workspace_file(&workspace.root)? else {
      return Ok((workspace, 0, IndexMap::new()));
    };
    if mode == WorkspaceOpen::Create {
      return Err(Self::already_exists(name).into());
    }
    let manifest: Manifest<String, Vec<(usize, PathBuf)>> = serde_json::from_reader(BufReader::new(file))?;
    if manifest.version != MANIFEST_VERSION || manifest.name != workspace.name {
      return Err(DecompError::io(format!("invalid search workspace manifest for {name:?}")).into());
    }
    let mut paths = IndexMap::with_capacity(manifest.jars.len());
    for (jar, path) in manifest.jars {
      if jar >= manifest.next_jar || !path.is_absolute() || paths.insert(jar, path).is_some() {
        return Err(DecompError::io("invalid JAR record in search workspace").into());
      }
    }
    paths.sort_unstable_keys();
    Ok((workspace, manifest.next_jar, paths))
  }

  pub(super) fn recent(limit: usize) -> Result<(usize, Vec<WorkspaceInfo>)> {
    let mut by_name = IndexMap::new();
    for root in workspace_roots()? {
      let folder = match fs::read_dir(root) {
        Ok(folder) => folder,
        Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
        Err(error) => return Err(error.into()),
      };
      for entry in folder {
        let entry = entry?;
        if !entry.file_type()?.is_dir() { continue; }
        if let Some(file) = workspace_file(&entry.path())? {
          let info: WorkspaceInfo = serde_json::from_reader(BufReader::new(file))?;
          by_name.entry(info.name).or_insert(info.last_opened_ms);
        }
      }
    }
    let mut workspaces: Vec<_> = by_name.into_iter().map(|(name, last_opened_ms)| WorkspaceInfo { name, last_opened_ms }).collect();
    workspaces.sort_unstable_by(|a, b| (Reverse(a.last_opened_ms), &a.name).cmp(&(Reverse(b.last_opened_ms), &b.name)));
    let total = workspaces.len();
    workspaces.truncate(limit);
    Ok((total, workspaces))
  }

  pub(super) fn mark_opened(&mut self) -> Result<()> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|error| DecompError::io(error.to_string()))?;
    self.last_opened_ms = u64::try_from(now.as_millis())?;
    Ok(())
  }

  pub(super) fn save<'a>(&self, next_jar: usize, jars: impl Iterator<Item = (usize, &'a Path)>) -> Result<()> {
    let mut jars: Vec<_> = jars.collect();
    jars.sort_unstable_by_key(|&(id, _)| id);
    let mut staged = NamedTempFile::new_in(&self.root)?;
    let mut writer = BufWriter::new(staged.as_file_mut());
    serde_json::to_writer(&mut writer, &Manifest {
      version: MANIFEST_VERSION, name: self.name.as_str(), last_opened_ms: self.last_opened_ms, next_jar, jars,
    })?;
    writer.flush()?;
    drop(writer);
    staged.as_file().sync_all()?;
    staged.persist(self.root.join("workspace.json"))?;
    Ok(())
  }
}

fn workspace_roots() -> Result<[PathBuf; 2]> {
  let home = std::env::home_dir().ok_or_else(|| DecompError::io("cannot locate the current user's home directory"))?;
  Ok([home.join(".rustflower/workspaces"), home.join(".vineflower/workspaces")])
}

fn workspace_key(name: &str) -> String {
  format!("{:x}", Sha1::digest(name.as_bytes()))
}

fn workspace_file(root: &Path) -> Result<Option<File>> {
  match File::open(root.join("workspace.json")) {
    Ok(file) => Ok(Some(file)),
    Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
    Err(error) => Err(error.into()),
  }
}
