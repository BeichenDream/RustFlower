//! Makes the Java runtime built into the decompiler (`resources/runtime.vfr`, see
//! `rustflower::util::runtime_pack`) from the jmods of a JDK. Every class is checked: read as a
//! library class, the reduced class has the structure of the class of the module.
//!
//! usage: pack_runtime <java home> <output file>

use std::path::Path;
use std::sync::Arc;

use rustflower::fernflower::decompiler_context::{self, DecompilerContext};
use rustflower::fernflower::extern_::logger::NoOpLogger;
use rustflower::fernflower::extern_::preferences;
use rustflower::structs::context::StructContext;
use rustflower::util::runtime_pack;

fn main() {
  let args: Vec<String> = std::env::args().skip(1).collect();
  let (home, out) = match (args.first(), args.get(1)) {
    (Some(h), Some(o)) => (h.clone(), o.clone()),
    _ => {
      eprintln!("usage: pack_runtime <java home> <output file>");
      std::process::exit(2);
    }
  };
  // the classes are read with the default options of the decompiler
  let context = DecompilerContext::new(preferences::defaults(), Arc::new(NoOpLogger::default()), Arc::new(StructContext::new()), None);
  decompiler_context::set_current_context(Some(Arc::new(context)));

  let (pack, report) = match runtime_pack::build(Path::new(&home), true) {
    Ok(r) => r,
    Err(e) => {
      eprintln!("error: {}", e.summary());
      std::process::exit(1);
    }
  };
  if let Err(e) = std::fs::write(&out, &pack) {
    eprintln!("error: {}: {}", out, e);
    std::process::exit(1);
  }
  let mb = |b: usize| b as f64 / 1048576.0;
  println!("Java {}: {} modules, {} classes ({:.1} MB) -> kept {:.1} MB, {} blocks, pack {:.1} MB", report.version, report.modules, report.classes, mb(report.class_bytes), mb(report.kept_bytes), report.blocks, mb(report.pack_bytes));
  println!("kept whole (not reducible): {}", report.kept_whole.len());
  for name in report.kept_whole.iter().take(20) {
    println!("  {}", name);
  }
  println!("kept whole (other structure when reduced): {}", report.mismatches.len());
  for name in report.mismatches.iter().take(20) {
    println!("  {}", name);
  }
}
