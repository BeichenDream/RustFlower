use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use dunce::simplified;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::class_source::ArchiveStamp;
use super::jar_directory::{self, is_jar, ScanError};
use crate::fernflower::decompiler::public_libraries::{self, Verdict};
use crate::fernflower::decompiler::savers::DirectoryResultSaver;
use crate::fernflower::decompiler_context;
use crate::fernflower::extern_::logger::{Logger, NoOpLogger, Severity};
use crate::fernflower::extern_::preferences as prefs;
use crate::fernflower::fernflower::Fernflower;
use crate::structs::source::JarContextSource;
use crate::{DecompError, Result};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct DecompileJars {
  /// Server-side path to a .jar file or a directory to scan recursively for .jar files.
  input: PathBuf,
  /// Server-side destination root. Each JAR gets a new subdirectory with its relative input path and original .jar suffix.
  output_dir: PathBuf,
  /// Skip JARs whose SHA-1 is confirmed public by a Maven repository result. Defaults to false. Unknown JARs remain eligible for decompilation.
  #[serde(default)]
  skip_public_libraries: bool,
  /// When `skip_public_libraries` is true, opt in to querying public repositories for uncached hashes. Defaults to false for cache-only classification.
  #[serde(default)]
  public_library_lookup: bool,
  /// Optional SHA-1 cache path on the server. Defaults to `.rustflower/public-libraries.tsv` in the server user's home directory, with fallback to the legacy cache.
  library_cache: Option<PathBuf>,
}

#[derive(Default, Serialize)]
pub(super) struct Report {
  succeeded: usize,
  partial: usize,
  failed: usize,
  skipped: usize,
  results: Vec<ArchiveResult>,
  scan_errors: Vec<ScanError>,
}

#[derive(Serialize)]
struct ArchiveResult {
  jar: PathBuf,
  output_dir: PathBuf,
  #[serde(flatten)]
  outcome: Outcome,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Outcome {
  Succeeded,
  Partial { error_count: usize, first_error: String },
  Failed { error: String },
  Skipped { repository: String, gav: Option<String> },
}

pub(super) fn run(request: DecompileJars, cancelled: impl Fn() -> bool) -> Result<Report> {
  let input = fs::canonicalize(&request.input).map_err(|error| path_error(&request.input, error))?;
  let metadata = fs::metadata(&input).map_err(|error| path_error(&input, error))?;
  let directory = metadata.is_dir();
  if !directory && !(metadata.is_file() && is_jar(&input)) {
    return Err(DecompError::illegal_argument(format!("expected a JAR or directory: {}", simplified(&input).display())));
  }
  let output = request.output_dir;
  fs::create_dir_all(&output).map_err(|error| path_error(&output, error))?;
  let output = fs::canonicalize(&output).map_err(|error| path_error(&output, error))?;
  let mut report = Report::default();
  let (base, jars) = if directory {
    let mut jars = Vec::new();
    report.scan_errors = jar_directory::scan(&input, Some(&output), &cancelled, |jar| jars.push(jar))?;
    (input, jars)
  } else {
    let base = input.parent().ok_or_else(|| DecompError::illegal_argument("JAR has no parent directory"))?.to_path_buf();
    (base, vec![input])
  };

  let mut public_jars =
    if request.skip_public_libraries { classify_jars(&jars, request.public_library_lookup, request.library_cache, &cancelled)? } else { Vec::new() }
      .into_iter();
  let options = HashMap::from([(prefs::INCLUDE_JAVA_RUNTIME.to_owned(), crate::util::jrt_finder::CURRENT.to_owned())]);
  for jar in jars {
    if cancelled() {
      return Err(DecompError::cancelled());
    }
    let relative = jar.strip_prefix(&base).map_err(|error| path_error(&jar, error))?;
    let output_dir = output.join(relative);
    let result = public_jars.next().unwrap_or(Ok(None)).and_then(|public| {
      if let Some(public) = public {
        if ArchiveStamp::read(&jar)? == public.stamp {
          return Ok(Outcome::Skipped { repository: public.repository, gav: public.gav });
        }
      }
      Ok(match decompile_one(&jar, &output, relative, &options)? {
        Some((error_count, first_error)) => Outcome::Partial { error_count, first_error },
        None => Outcome::Succeeded,
      })
    });
    let outcome = match result {
      Ok(outcome) => outcome,
      Err(error) => Outcome::Failed { error: error.to_string() },
    };
    match &outcome {
      Outcome::Succeeded => report.succeeded += 1,
      Outcome::Partial { .. } => report.partial += 1,
      Outcome::Failed { .. } => report.failed += 1,
      Outcome::Skipped { .. } => report.skipped += 1,
    }
    report.results.push(ArchiveResult {
      jar: simplified(&jar).to_path_buf(),
      output_dir: simplified(&output_dir).to_path_buf(),
      outcome,
    });
  }
  Ok(report)
}

struct PublicJar {
  stamp: ArchiveStamp,
  repository: String,
  gav: Option<String>,
}

fn classify_jars(jars: &[PathBuf], online: bool, cache_file: Option<PathBuf>, cancelled: impl Fn() -> bool) -> Result<Vec<Result<Option<PublicJar>>>> {
  let mut hashes = Vec::with_capacity(jars.len());
  let mut stamps = Vec::with_capacity(jars.len());
  for path in jars {
    if cancelled() {
      return Err(DecompError::cancelled());
    }
    stamps.push(ArchiveStamp::read(path).and_then(|stamp| {
      let mut file = fs::File::open(path).map_err(|error| path_error(path, error))?;
      hashes.push(public_libraries::sha1_hex(&mut file, None).map_err(|error| path_error(path, error))?);
      Ok(stamp)
    }));
  }
  let mut verdicts = public_libraries::classify(&hashes, online, cache_file, &NoOpLogger::default()).into_iter();
  Ok(
    stamps
      .into_iter()
      .map(|result| {
        result.map(|stamp| match verdicts.next().flatten() {
          Some(Verdict::Public { repository, gav }) => Some(PublicJar { stamp, repository, gav }),
          _ => None,
        })
      })
      .collect(),
  )
}

fn path_error(path: &Path, error: impl std::fmt::Display) -> DecompError {
  DecompError::io(format!("{}: {error}", simplified(path).display()))
}

fn output_parent(root: &Path, relative: &Path) -> Result<PathBuf> {
  let mut parent = root.to_path_buf();
  for component in relative {
    parent.push(component);
    match fs::create_dir(&parent) {
      Ok(()) => {}
      Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
        let resolved = parent.canonicalize().map_err(|error| path_error(&parent, error))?;
        if !resolved.starts_with(root) || !resolved.is_dir() {
          return Err(DecompError::io(format!("invalid output directory: {}", simplified(&parent).display())));
        }
        parent = resolved;
      }
      Err(error) => return Err(path_error(&parent, error)),
    }
  }
  Ok(parent)
}

fn decompile_one(jar: &Path, output: &Path, relative: &Path, options: &HashMap<String, String>) -> Result<Option<(usize, String)>> {
  let source = JarContextSource::new(jar)?;
  source.validate_folder_entries()?;

  let name = relative.file_name().ok_or_else(|| DecompError::illegal_argument("JAR name is missing"))?;
  let parent = output_parent(output, relative.parent().unwrap_or_else(|| Path::new("")))?;
  // A fixed name makes directory creation exclusive. The guard removes a failed output.
  let folder = tempfile::Builder::new().prefix(name).rand_bytes(0).tempdir_in(&parent).map_err(|error| path_error(&parent.join(name), error))?;
  let logger = Arc::new(ArchiveErrors::default());
  let saver = Arc::new(DirectoryResultSaver::new(folder.path()));
  let mut engine = Fernflower::new(saver, options, logger.clone()).inspect_err(|_| decompiler_context::set_current_context(None))?;
  let result = engine.add_source(Arc::new(source)).and_then(|()| engine.decompile_context());
  engine.clear_context();
  result?;
  let errors = logger.0.lock()?.take();
  let _ = folder.keep();
  Ok(errors)
}

#[derive(Default)]
struct ArchiveErrors(Mutex<Option<(usize, String)>>);

impl Logger for ArchiveErrors {
  fn severity(&self) -> Severity {
    Severity::Error
  }

  fn set_severity(&self, _: Severity) {}

  fn write_message(&self, message: &str, severity: Severity) {
    if self.accepts(severity) {
      if let Ok(mut errors) = self.0.lock() {
        if let Some((count, _)) = errors.as_mut() {
          *count += 1;
        } else {
          *errors = Some((1, message.to_owned()));
        }
      }
    }
  }

  fn start_method_with_descriptor(&self, _: &str, _: &str) {}
}
