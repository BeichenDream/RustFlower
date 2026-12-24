//! Port of `KotlinImportCollector` (the collector behaviour itself is part of the core
//! [`ImportCollector`](crate::fernflower::collectors::import_collector::ImportCollector)).

use crate::fernflower::collectors::import_collector::ImportCollector;
use crate::ir::ctx::Ctx;
use crate::util::text_buffer::TextBuffer;

use super::ktypes::{KOTLIN_TO_JAVA_LANG, KOTLIN_TO_JAVA_UTIL};

fn kotlin_classes() -> impl Iterator<Item = &'static str> {
  KOTLIN_TO_JAVA_LANG.keys().copied().chain(KOTLIN_TO_JAVA_UTIL.keys().copied())
}

/// `new KotlinImportCollector(collector)` in place of the given collector.
pub fn make_kotlin(imports: &mut ImportCollector) {
  imports.to_kotlin(kotlin_classes());
}

/// `DecompilerContext.setImportCollector(new KotlinImportCollector(DecompilerContext.getImportCollector()))`
pub fn use_kotlin_imports(ctx: &mut Ctx) {
  make_kotlin(&mut ctx.imports);
}

/// `new KotlinImportCollector(importCollector).writeImports(buffer, true)`
pub fn write_imports(imports: &ImportCollector, buffer: &mut TextBuffer) {
  let mut collector = imports.clone();
  make_kotlin(&mut collector);
  collector.write_imports(buffer, true);
}
