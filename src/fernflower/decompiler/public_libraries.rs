//! Public libraries: is a jar an artifact published in a public Maven repository? It is looked up
//! by its SHA-1 through the search APIs of public repositories, in the order of [`REPOSITORIES`]
//! (the first that has it answers): deps.dev (Google's index of Maven Central, Google's Maven
//! repository and others), Maven Central, and repositories with artifacts of their own that are not
//! in Maven Central (JBoss, Spring, Jenkins, Gradle, OSGeo, Eclipse, WSO2, JFrog).
//!
//! Every answer of a repository (it has the jar, or not) is kept in a cache file in the home
//! directory of the user (`.rustflower/public-libraries.tsv`): a repository is not asked again about
//! a jar it answered for. A lookup that failed (time out, error) is no answer; the jar is asked
//! about again next time.

use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use serde_json::Value;
use sha1::{Digest, Sha1};

use crate::fernflower::extern_::logger::{Logger, Severity};

/// What is known about a jar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
  /// Published in the repository `repository`, as `gav` (`group:artifact:version`) if it says.
  Public { repository: String, gav: Option<String> },
  /// Not published in any of the repositories.
  NotPublic,
}

/// Lookups at the same time (each one mostly waits for a repository).
const LOOKUP_THREADS: usize = 8;
/// A repository that failed this many lookups in a row is not asked any more.
const MAX_FAILURES: usize = 3;
/// The answers are small: more of a response is not read.
const MAX_RESPONSE: u64 = 1 << 20;

/// Hashes and copies what goes through it.
struct Tee<'a> {
  hasher: Sha1,
  copy: Option<&'a mut dyn Write>,
}

impl Write for Tee<'_> {
  fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
    if let Some(copy) = self.copy.as_mut() {
      copy.write_all(buf)?;
    }
    self.hasher.update(buf);
    Ok(buf.len())
  }

  fn flush(&mut self) -> std::io::Result<()> {
    match self.copy.as_mut() {
      Some(copy) => copy.flush(),
      None => Ok(()),
    }
  }
}

/// The SHA-1 (lower-case hex) of the bytes `reader` gives; they are also written to `copy`.
pub fn sha1_hex(reader: &mut dyn Read, copy: Option<&mut dyn Write>) -> std::io::Result<String> {
  let mut tee = Tee { hasher: Sha1::new(), copy };
  std::io::copy(reader, &mut tee)?;
  tee.flush()?;
  Ok(tee.hasher.finalize().iter().map(|b| format!("{:02x}", b)).collect())
}

fn is_sha1(s: &str) -> bool {
  s.len() == 40 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Reuse previous lookups without copying or modifying the legacy cache.
fn load_user_cache(home: &Path, known: &mut Answers) -> PathBuf {
  load_cache(&home.join(".vineflower/public-libraries.tsv"), known);
  let current = home.join(".rustflower/public-libraries.tsv");
  load_cache(&current, known);
  current
}

/// What a repository says about a jar.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Answer {
  /// It has it (as `group:artifact:version`, if it says).
  Found(Option<String>),
  NotFound,
}

/// The answers of the repositories about jars: by SHA-1, by repository.
type Answers = HashMap<String, HashMap<String, Answer>>;

/// A new answer: the SHA-1 of the jar, the repository, what it said.
type NewAnswer = (String, &'static str, Answer);

/// The answers in the cache file: one line per answer, `sha1 TAB repository TAB found TAB gav` or
/// `sha1 TAB repository TAB not-found`.
fn load_cache(file: &Path, known: &mut Answers) {
  let Ok(f) = File::open(file) else {
    return;
  };
  for line in BufReader::new(f).lines().map_while(std::io::Result::ok) {
    let mut fields = line.split('\t');
    let (Some(sha1), Some(repository), Some(kind)) = (fields.next(), fields.next(), fields.next()) else {
      continue;
    };
    if !is_sha1(sha1) || repository.is_empty() {
      continue;
    }
    let answer = match kind {
      "found" => Answer::Found(fields.next().filter(|g| !g.is_empty()).map(str::to_string)),
      "not-found" => Answer::NotFound,
      _ => continue,
    };
    known.entry(sha1.to_string()).or_default().insert(repository.to_string(), answer);
  }
}

/// Adds `answers` to the cache file.
fn save_cache(file: &Path, answers: &[NewAnswer]) -> std::io::Result<()> {
  // (the coordinates come from the repositories: no tabs or line breaks in them)
  let clean = |s: &str| s.replace(['\t', '\r', '\n'], " ");
  let mut text = String::new();
  for (sha1, repository, answer) in answers {
    match answer {
      Answer::Found(gav) => text.push_str(&format!("{}\t{}\tfound\t{}\n", sha1, repository, clean(gav.as_deref().unwrap_or("")))),
      Answer::NotFound => text.push_str(&format!("{}\t{}\tnot-found\n", sha1, repository)),
    }
  }
  if let Some(parent) = file.parent() {
    std::fs::create_dir_all(parent)?;
  }
  // (one write: concurrent runs do not mix their lines)
  OpenOptions::new().create(true).append(true).open(file)?.write_all(text.as_bytes())
}

/// What the answers about a jar say: public if a repository has it (the first that answered so),
/// not public if every repository said it does not, else not known yet.
fn verdict(answers: Option<&HashMap<String, Answer>>) -> Option<Verdict> {
  let answers = answers?;
  let found = |name: &str| match answers.get(name) {
    Some(Answer::Found(gav)) => Some(Verdict::Public { repository: name.to_string(), gav: gav.clone() }),
    _ => None,
  };
  if let Some(public) = REPOSITORIES.iter().find_map(|r| found(r.name)) {
    return Some(public);
  }
  // (a repository not asked any more said it has it: it is still public)
  let mut names: Vec<&String> = answers.keys().collect();
  names.sort();
  if let Some(public) = names.into_iter().find_map(|name| found(name)) {
    return Some(public);
  }
  REPOSITORIES.iter().all(|r| answers.get(r.name) == Some(&Answer::NotFound)).then_some(Verdict::NotPublic)
}

/// Why a repository did not answer.
enum Failure {
  /// It could not be reached (connection, time out).
  Unreachable(String),
  /// Its answer was an error or not as expected.
  Failed(String),
}

impl Failure {
  fn message(&self) -> &str {
    match self {
      Failure::Unreachable(m) | Failure::Failed(m) => m,
    }
  }
}

/// A repository with a search by SHA-1.
struct Repository {
  name: &'static str,
  /// The URL of the search for a SHA-1 (`{sha1}` is replaced by it, `{sha1-base64}` by its bytes in
  /// URL-encoded base64).
  url: &'static str,
  /// The `Accept` header of the request.
  accept: Option<&'static str>,
  /// The HTTP status of an answer that says "not found" (instead of an empty result list).
  not_found_status: Option<u16>,
  /// The answer in the JSON of a response (`None` if it is not as expected).
  answer: fn(&Value) -> Option<Answer>,
}

/// The repositories, in the order they are asked. Each was checked to answer the search for an
/// artifact it has (and an empty one for an unknown SHA-1).
static REPOSITORIES: [Repository; 10] = [
  // Google's index of Maven Central, Google's Maven repository (Android), Jenkins and more: first,
  // it answers fast (the search of Maven Central often does not answer several at a time)
  Repository { name: "deps.dev", url: "https://api.deps.dev/v3/query?hash.type=SHA1&hash.value={sha1-base64}", accept: None, not_found_status: Some(404), answer: deps_dev_answer },
  Repository { name: "maven-central", url: "https://search.maven.org/solrsearch/select?q=1:%22{sha1}%22&rows=1&wt=json", accept: None, not_found_status: None, answer: solr_answer },
  Repository { name: "jboss-nexus", url: "https://repository.jboss.org/nexus/service/rest/v1/search?sha1={sha1}", accept: None, not_found_status: None, answer: nexus_answer },
  Repository { name: "spring", url: "https://repo.spring.io/artifactory/api/search/checksum?sha1={sha1}", accept: None, not_found_status: None, answer: artifactory_answer },
  Repository { name: "jenkins", url: "https://repo.jenkins-ci.org/artifactory/api/search/checksum?sha1={sha1}", accept: None, not_found_status: None, answer: artifactory_answer },
  Repository { name: "gradle", url: "https://repo.gradle.org/artifactory/api/search/checksum?sha1={sha1}", accept: None, not_found_status: None, answer: artifactory_answer },
  Repository { name: "osgeo", url: "https://repo.osgeo.org/service/rest/v1/search?sha1={sha1}", accept: None, not_found_status: None, answer: nexus_answer },
  Repository { name: "eclipse", url: "https://repo.eclipse.org/service/rest/v1/search?sha1={sha1}", accept: None, not_found_status: None, answer: nexus_answer },
  Repository { name: "wso2", url: "https://maven.wso2.org/nexus/service/local/lucene/search?sha1={sha1}", accept: Some("application/json"), not_found_status: None, answer: nexus2_answer },
  Repository { name: "jfrog", url: "https://releases.jfrog.io/artifactory/api/search/checksum?sha1={sha1}", accept: None, not_found_status: None, answer: artifactory_answer },
];

/// The URL of the search of `repository` for `sha1`.
fn search_url(repository: &Repository, sha1: &str) -> String {
  let mut url = repository.url.replace("{sha1}", sha1);
  if url.contains("{sha1-base64}") {
    use base64::Engine;
    let bytes: Vec<u8> = (0..sha1.len() / 2).filter_map(|i| sha1.get(2 * i..2 * i + 2).and_then(|h| u8::from_str_radix(h, 16).ok())).collect();
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes).replace('+', "%2B").replace('/', "%2F").replace('=', "%3D");
    url = url.replace("{sha1-base64}", &encoded);
  }
  url
}

fn gav(group: Option<&Value>, artifact: Option<&Value>, version: Option<&Value>) -> Option<String> {
  Some(format!("{}:{}:{}", group?.as_str()?, artifact?.as_str()?, version?.as_str()?))
}

/// The first of a list (`None`: no list), as found or not.
fn first(list: Option<&Value>, found: impl FnOnce(&Value) -> Option<String>) -> Option<Answer> {
  Some(match list?.as_array()?.first() {
    Some(item) => Answer::Found(found(item)),
    None => Answer::NotFound,
  })
}

/// Maven Central (Solr): `{"response": {"docs": [{"g": .., "a": .., "v": ..}]}}`
fn solr_answer(json: &Value) -> Option<Answer> {
  first(json.get("response")?.get("docs"), |doc| gav(doc.get("g"), doc.get("a"), doc.get("v")))
}

/// deps.dev: `{"results": [{"version": {"versionKey": {"system": "MAVEN", "name": "<group>:<artifact>", "version": ..}}}]}`
fn deps_dev_answer(json: &Value) -> Option<Answer> {
  first(json.get("results"), |result| {
    let key = result.get("version")?.get("versionKey")?;
    Some(format!("{}:{}", key.get("name")?.as_str()?, key.get("version")?.as_str()?))
  })
}

/// Nexus 3: `{"items": [{"group": .., "name": .., "version": ..}]}`
fn nexus_answer(json: &Value) -> Option<Answer> {
  first(json.get("items"), |item| gav(item.get("group"), item.get("name"), item.get("version")))
}

/// Nexus 2 (Lucene search): `{"data": [{"groupId": .., "artifactId": .., "version": ..}]}`
fn nexus2_answer(json: &Value) -> Option<Answer> {
  first(json.get("data"), |item| gav(item.get("groupId"), item.get("artifactId"), item.get("version")))
}

/// Artifactory: `{"results": [{"uri": ".../api/storage/<repository>/<group path>/<artifact>/<version>/<file>"}]}`:
/// the coordinates are those of the Maven layout of the storage path (the URI is not requested).
fn artifactory_answer(json: &Value) -> Option<Answer> {
  first(json.get("results"), |result| result.get("uri").and_then(Value::as_str).and_then(gav_of_storage_uri))
}

fn gav_of_storage_uri(uri: &str) -> Option<String> {
  let path = uri.get(uri.find("/api/storage/")? + "/api/storage/".len()..)?;
  let path = path.split('?').next().unwrap_or(path);
  let segments: Vec<&str> = path.split('/').collect();
  // repository, group (at least one segment), artifact, version, file
  if segments.len() < 5 || segments.iter().any(|s| s.is_empty()) {
    return None;
  }
  let n = segments.len();
  let group = segments.get(1..n - 3)?.join(".");
  Some(format!("{}:{}:{}", group, segments.get(n - 3)?, segments.get(n - 2)?))
}

/// The state of a repository during the lookups.
#[derive(Default)]
struct RepositoryState {
  failures: AtomicUsize,
  given_up: AtomicBool,
  last_failure: Mutex<Option<String>>,
}

impl RepositoryState {
  fn answered(&self) {
    self.failures.store(0, Ordering::Relaxed);
  }

  fn failed(&self, failure: &Failure) {
    if let Ok(mut last) = self.last_failure.lock() {
      *last = Some(failure.message().to_string());
    }
    if self.failures.fetch_add(1, Ordering::Relaxed) + 1 >= MAX_FAILURES {
      self.given_up.store(true, Ordering::Relaxed);
    }
  }
}

fn query(agent: &ureq::Agent, repository: &Repository, sha1: &str) -> Result<Answer, Failure> {
  let mut request = agent.get(&search_url(repository, sha1));
  if let Some(accept) = repository.accept {
    request = request.set("Accept", accept);
  }
  let response = match request.call() {
    Ok(r) => r,
    Err(ureq::Error::Status(code, _)) if repository.not_found_status == Some(code) => return Ok(Answer::NotFound),
    Err(ureq::Error::Status(code, _)) => return Err(Failure::Failed(format!("HTTP status {}", code))),
    Err(ureq::Error::Transport(t)) => return Err(Failure::Unreachable(t.to_string())),
  };
  let json: Value = serde_json::from_reader(response.into_reader().take(MAX_RESPONSE)).map_err(|e| Failure::Failed(e.to_string()))?;
  (repository.answer)(&json).ok_or_else(|| Failure::Failed("unexpected answer".to_string()))
}

/// Asks the repositories that did not answer yet about the jar (`known`: the answers so far),
/// until one has it: their answers.
fn lookup(agent: &ureq::Agent, sha1: &str, known: Option<&HashMap<String, Answer>>, states: &[RepositoryState]) -> Vec<(&'static str, Answer)> {
  let mut answers = Vec::new();
  for (repository, state) in REPOSITORIES.iter().zip(states) {
    if known.is_some_and(|k| k.contains_key(repository.name)) || state.given_up.load(Ordering::Relaxed) {
      continue;
    }
    // (no second try: a failed lookup is no answer, the repository is asked again next time)
    match query(agent, repository, sha1) {
      Ok(answer) => {
        state.answered();
        let found = matches!(answer, Answer::Found(_));
        answers.push((repository.name, answer));
        if found {
          break;
        }
      }
      Err(failure) => state.failed(&failure),
    }
  }
  answers
}

/// What is known about the jars with the SHA-1s `sha1s` (`None`: not known): from the answers in
/// the cache file (`cache_file`, or the default one) and, if `online`, the repositories that did
/// not answer yet (their answers are added to the cache file).
pub fn classify(sha1s: &[String], online: bool, cache_file: Option<PathBuf>, logger: &dyn Logger) -> Vec<Option<Verdict>> {
  if sha1s.is_empty() {
    return Vec::new();
  }
  let mut known = Answers::new();
  let file = if let Some(path) = cache_file {
    load_cache(&path, &mut known);
    Some(path)
  } else {
    dirs::home_dir().map(|home| load_user_cache(&home, &mut known))
  };
  if online {
    // Keep a stable order while asking about each unknown hash only once.
    let mut seen = HashSet::new();
    let unknown: Vec<_> = sha1s
      .iter()
      .filter(|sha1| verdict(known.get(sha1.as_str())).is_none() && seen.insert(sha1.as_str()))
      .map(String::as_str)
      .collect();
    if !unknown.is_empty() {
      let new = look_up(&unknown, &known, logger);
      if let Some(file) = &file {
        if !new.is_empty() {
          if let Err(e) = save_cache(file, &new) {
            logger.write_message(&format!("Cannot save the library cache {}: {}", file.display(), e), Severity::Warn);
          }
        }
      }
      for (sha1, repository, answer) in new {
        known.entry(sha1).or_default().insert(repository.to_string(), answer);
      }
    }
  }
  sha1s.iter().map(|s| verdict(known.get(s))).collect()
}

/// Looks the jars `unknown` up in the repositories that did not answer about them yet (`known`):
/// the new answers.
fn look_up(unknown: &[&str], known: &Answers, logger: &dyn Logger) -> Vec<NewAnswer> {
  logger.write_message(&format!("Looking up {} jars in public Maven repositories", unknown.len()), Severity::Info);
  let agent = ureq::AgentBuilder::new()
    .timeout_connect(Duration::from_secs(5))
    .timeout(Duration::from_secs(10))
    .redirects(0)
    .try_proxy_from_env(true)
    .user_agent("rustflower")
    .build();
  let states: Vec<RepositoryState> = REPOSITORIES.iter().map(|_| RepositoryState::default()).collect();
  let next = AtomicUsize::new(0);
  let answers: Mutex<Vec<NewAnswer>> = Mutex::new(Vec::new());
  let work = || loop {
    let i = next.fetch_add(1, Ordering::Relaxed);
    let Some(sha1) = unknown.get(i) else {
      break;
    };
    let new = lookup(&agent, sha1, known.get(*sha1), &states);
    if let Ok(mut a) = answers.lock() {
      a.extend(new.into_iter().map(|(repository, answer)| (sha1.to_string(), repository, answer)));
    }
  };
  std::thread::scope(|scope| {
    let mut spawned = 0;
    for _ in 0..LOOKUP_THREADS.min(unknown.len()) {
      if std::thread::Builder::new().name("rustflower-lookup".to_string()).spawn_scoped(scope, work).is_ok() {
        spawned += 1;
      }
    }
    // without a thread of their own the jars are looked up here
    if spawned == 0 {
      work();
    }
  });
  for (repository, state) in REPOSITORIES.iter().zip(&states) {
    if state.given_up.load(Ordering::Relaxed) {
      let reason = state.last_failure.lock().ok().and_then(|l| l.clone()).unwrap_or_default();
      logger.write_message(&format!("Stopped looking up jars in {} ({}): it is asked again next time", repository.name, reason), Severity::Warn);
    }
  }
  let mut answers = answers.into_inner().unwrap_or_default();
  // (the cache file in the order of the jars and the repositories)
  answers.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| repository_index(a.1).cmp(&repository_index(b.1))));
  answers
}

fn repository_index(name: &str) -> usize {
  REPOSITORIES.iter().position(|r| r.name == name).unwrap_or(usize::MAX)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn sha1_of_bytes() {
    let mut copy = Vec::new();
    let hex = sha1_hex(&mut &b"abc"[..], Some(&mut copy)).ok();
    assert_eq!(hex.as_deref(), Some("a9993e364706816aba3e25717850c26c9cd0d89d"));
    assert_eq!(copy, b"abc");
  }

  #[test]
  fn deps_dev_search_url() {
    let url = REPOSITORIES.iter().find(|r| r.name == "deps.dev").map(|r| search_url(r, "a9993e364706816aba3e25717850c26c9cd0d89d"));
    assert_eq!(url.as_deref(), Some("https://api.deps.dev/v3/query?hash.type=SHA1&hash.value=qZk%2BNkcGgWq6PiVxeFDCbJzQ2J0%3D"));
  }

  #[test]
  fn coordinates_of_a_storage_uri() {
    let uri = "https://repo.spring.io/artifactory/api/storage/libs-milestone-local/org/springframework/spring-core/6.2.0-M1/spring-core-6.2.0-M1.jar";
    assert_eq!(gav_of_storage_uri(uri).as_deref(), Some("org.springframework:spring-core:6.2.0-M1"));
    assert_eq!(gav_of_storage_uri("https://x/api/storage/repo//a/1/a.jar"), None);
    assert_eq!(gav_of_storage_uri("https://x/api/storage/repo/a/1/a.jar"), None);
  }

  #[test]
  fn merged_user_cache_keeps_the_legacy_file_read_only() -> std::io::Result<()> {
    let dir = tempfile::tempdir()?;
    let legacy = dir.path().join(".vineflower/public-libraries.tsv");
    let hash = "a9993e364706816aba3e25717850c26c9cd0d89d";
    save_cache(&legacy, &[(hash.into(), "deps.dev", Answer::NotFound), (hash.into(), "spring", Answer::NotFound)])?;
    let original = std::fs::read(&legacy)?;
    let mut known = Answers::new();
    let current = load_user_cache(dir.path(), &mut known);
    assert_eq!(current, dir.path().join(".rustflower/public-libraries.tsv"));
    assert_eq!(known.get(hash).and_then(|k| k.get("deps.dev")), Some(&Answer::NotFound));
    assert!(!current.exists());
    save_cache(&current, &[(hash.into(), "deps.dev", Answer::Found(None))])?;
    known.clear();
    load_user_cache(dir.path(), &mut known);
    assert_eq!(known.get(hash).and_then(|k| k.get("deps.dev")), Some(&Answer::Found(None)));
    assert_eq!(known.get(hash).and_then(|k| k.get("spring")), Some(&Answer::NotFound));
    assert_eq!(std::fs::read(&legacy)?, original);
    Ok(())
  }

  #[test]
  fn cache_round_trip() {
    let dir = tempfile::tempdir().ok();
    let Some(dir) = dir else {
      return;
    };
    let file = dir.path().join("cache.tsv");
    let a = "a9993e364706816aba3e25717850c26c9cd0d89d".to_string();
    let b = "0000000000000000000000000000000000000000".to_string();
    let answers: Vec<NewAnswer> =
      vec![(a.clone(), "deps.dev", Answer::NotFound), (a.clone(), "maven-central", Answer::Found(Some("g:a:1".to_string()))), (b.clone(), "deps.dev", Answer::NotFound)];
    assert!(save_cache(&file, &answers).is_ok());
    let mut known = Answers::new();
    load_cache(&file, &mut known);
    assert_eq!(known.get(&a).and_then(|k| k.get("maven-central")), Some(&Answer::Found(Some("g:a:1".to_string()))));
    assert_eq!(known.get(&a).and_then(|k| k.get("deps.dev")), Some(&Answer::NotFound));
    assert_eq!(verdict(known.get(&a)), Some(Verdict::Public { repository: "maven-central".to_string(), gav: Some("g:a:1".to_string()) }));
    // (the other repositories did not answer about b yet)
    assert_eq!(verdict(known.get(&b)), None);
  }

  #[test]
  fn not_public_once_every_repository_answered() {
    let mut answers: HashMap<String, Answer> = REPOSITORIES.iter().skip(1).map(|r| (r.name.to_string(), Answer::NotFound)).collect();
    assert_eq!(verdict(Some(&answers)), None);
    answers.insert("deps.dev".to_string(), Answer::NotFound);
    assert_eq!(verdict(Some(&answers)), Some(Verdict::NotPublic));
    assert_eq!(verdict(None), None);
  }
}
