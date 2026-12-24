//! Search Java archives using the flat index and benchmark query workloads.
//!
//! Run with `workload.json input.jar [more.jar ...]` to measure queries.
//! The timings include finding, materializing and sorting all hits.
//! The first measurement is taken after the index is built.
//!
//! Example workload file
//!
//!     {"warm_rounds": 7, "queries": [
//!       {"label": "timeout literals", "query": {"kind": "strings", "value": "timeout"}},
//!       {"label": "String.length calls", "query": {"kind": "method_references",
//!         "symbol": "java.lang.String.length()"}}
//!     ]}
//!
//! String matches are case sensitive. The index records direct JVM instruction references.
//! Subtypes and dispatch references reuse a class hierarchy over the input JARs.
//! Set include_hits to report the complete sorted results for each query.
//!
//! Run with `--session [input.jar ...]` for a persistent-per-process session using flat.
//! Send one JSON command per line and read one JSON reply per command.
//!
//!     {"op":"add","path":"app.jar"}
//!     {"op":"list"}
//!     {"op":"list_classes","prefix":"com.example"}
//!     {"op":"list_methods","class_name":"com.example.Main"}
//!     {"op":"query","query":{"kind":"method_references","symbol":"java.lang.String.length()"}}
//!     {"op":"find_call_chains","to":{"symbol":"java.lang.String.length()"}}
//!     {"op":"find_call_chains","from":{"symbol":"com.example.Main.run()"},"to":{"symbol":"java.lang.String.length()"}}
//!     {"op":"get_class","jar":0,"entry":"com/example/Main.class"}
//!     {"op":"remove","jar":0}
//!
//! An explicit leading `flat` is also accepted by each command.

use std::fs::File;
use std::io::{self, Write};
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use rustflower::DecompError;

use rustflower::search::{query_with_hierarchy, run_session, FlatCollection, Hierarchy, Hit, PoolStats, Query, Result};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Workload {
  warm_rounds: NonZeroUsize,
  queries: Vec<NamedQuery>,
  #[serde(default)]
  include_hits: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NamedQuery {
  label: String,
  query: Query,
}

#[derive(Serialize)]
struct Report {
  backend: &'static str,
  jars: usize,
  build_ms: f64,
  disk_bytes: u64,
  pool: PoolStats,
  queries: Vec<QueryReport>,
}

#[derive(Serialize)]
struct QueryReport {
  label: String,
  hits: usize,
  sha1: String,
  first_ms: f64,
  warm_median_ms: f64,
  raw_scan_median_ms: Option<f64>,
  // Keep the JSON report compatible with existing benchmark readers.
  candidate_classes: Option<usize>,
  candidate_strings: Option<usize>,
  #[serde(skip_serializing_if = "Option::is_none")]
  results: Option<Vec<Hit>>,
}

fn benchmark(workload: Workload, hierarchy: Option<Hierarchy>, index: &FlatCollection) -> Result<Vec<QueryReport>> {
  let mut reports = Vec::with_capacity(workload.queries.len());
  for query in workload.queries {
    let timed = || -> Result<_> {
      let start = Instant::now();
      let result = query_with_hierarchy(&query.query, hierarchy.as_ref(), |query, aliases| index.query(query, aliases))?;
      Ok((result, start.elapsed()))
    };
    let (first, duration) = timed()?;
    let (hits, digest) = (first.hits.len(), hit_fingerprint(&first.hits)?);
    let candidate_strings = first.pool_scan.map(|(count, _)| count);
    let results = workload.include_hits.then_some(first.hits);

    let mut timings = Vec::with_capacity(workload.warm_rounds.get());
    let mut raw_timings = Vec::new();
    for _ in 0..workload.warm_rounds.get() {
      let (result, elapsed) = timed()?;
      if result.hits.len() != hits || hit_fingerprint(&result.hits)? != digest {
        return Err(DecompError::illegal_state(format!("query result changed between runs: {}", query.label)).into());
      }
      timings.push(elapsed);
      if let Some((_, time)) = result.pool_scan {
        raw_timings.push(time);
      }
    }
    reports.push(QueryReport {
      label: query.label,
      hits,
      sha1: digest,
      first_ms: milliseconds(duration),
      warm_median_ms: median_ms(&mut timings).ok_or_else(|| DecompError::illegal_state("no timings"))?,
      raw_scan_median_ms: median_ms(&mut raw_timings),
      candidate_classes: None,
      candidate_strings,
      results,
    });
  }
  Ok(reports)
}

fn milliseconds(duration: Duration) -> f64 {
  duration.as_secs_f64() * 1_000.0
}

fn median_ms(durations: &mut [Duration]) -> Option<f64> {
  durations.sort_unstable();
  let mid = durations.len() / 2;
  let upper = milliseconds(*durations.get(mid)?);
  if durations.len().is_multiple_of(2) {
    Some((upper + milliseconds(*durations.get(mid.checked_sub(1)?)?)) * 0.5)
  } else {
    Some(upper)
  }
}

fn hit_fingerprint(hits: &[Hit]) -> Result<String> {
  struct HashWriter(Sha1);
  impl Write for HashWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
      self.0.update(bytes);
      Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
      Ok(())
    }
  }
  let mut writer = HashWriter(Sha1::new());
  serde_json::to_writer(&mut writer, hits)?;
  Ok(format!("{:x}", writer.0.finalize()))
}

fn run() -> Result<()> {
  let mut args = std::env::args_os().skip(1);
  let usage = || {
    DecompError::illegal_argument(concat!(
      "usage: rustflower-search-bench [flat] workload.json input.jar [more.jar ...]\n",
      "       rustflower-search-bench [flat] --session [input.jar ...]"
    ))
  };
  let mut input = args.next().ok_or_else(usage)?;
  if input == "flat" {
    input = args.next().ok_or_else(usage)?;
  }
  let jars: Vec<PathBuf> = args.map(PathBuf::from).collect();
  if input == "--session" {
    return run_session(&jars, io::stdin().lock(), io::stdout().lock());
  }
  let workload: Workload = serde_json::from_reader(File::open(input)?)?;
  if jars.is_empty() || workload.queries.is_empty() {
    return Err(usage().into());
  }
  for query in &workload.queries {
    query.query.validate()?;
  }

  let mut hierarchy = workload.queries.iter().any(|query| query.query.needs_hierarchy()).then(Hierarchy::default);
  let start = Instant::now();
  let index = FlatCollection::build(&jars, hierarchy.as_mut())?;
  let hierarchy = hierarchy.map(Hierarchy::finish).transpose()?;
  let build_ms = milliseconds(start.elapsed());
  let queries = benchmark(workload, hierarchy, &index)?;
  let mut output = io::stdout().lock();
  serde_json::to_writer(
    &mut output,
    &Report {
      backend: "flat",
      jars: jars.len(),
      build_ms,
      disk_bytes: index.disk_bytes(),
      pool: index.pool_stats(),
      queries,
    },
  )?;
  writeln!(output)?;
  Ok(())
}

fn main() -> ExitCode {
  match run() {
    Ok(()) => ExitCode::SUCCESS,
    Err(error) => {
      let _ = writeln!(io::stderr().lock(), "{error}");
      ExitCode::FAILURE
    }
  }
}
