//! Decompilation of the classes of a context unit in batches, on one or more threads.
//!
//! Java decompiles the classes of a unit on a thread pool whose threads share one class tree, so
//! whether the processing of a class sees the state of another class depends on timing. Here the
//! top-level classes are split into groups that never read each other's state, every batch of
//! groups is decompiled in a fresh context of its own, and within a batch the classes keep their
//! original order (all are processed, then all are written, as in the sequential case). The
//! result is identical to decompiling the unit sequentially.
//!
//! A batch keeps the decompiled code of its classes until they are written, and frees it then:
//! every group is a batch of its own, so that little is kept, also when a single thread
//! decompiles them one after the other.
//!
//! Decompiling a top-level class reads state created by the decompilation of another top-level
//! class only through the nested classes of the latter:
//! - anonymous, local and lambda classes (written inline; Kotlin reuses the anonymous classes of
//!   inline functions in other files, and their variables are renamed with the context of the
//!   class that creates them),
//! - non-static inner classes (the synthetic parameters of their constructors),
//! - synthetic classes (e.g. the switch maps of enum switches),
//! - all of these also when they are top-level classes themselves (without inner class
//!   decompilation, or without inner class attributes): synthetic classes and classes named like
//!   nested classes count then,
//! - nested classes whose enclosing method is in another class (`ClassNode.enclosing_classes`).
//!
//! Two top-level classes therefore belong to one group when one of them references such a
//! nested class of the other: in its class constants, its inner class attribute or its
//! enclosing method attribute.
//!
//! Plugin languages (Kotlin) keep data on the shared class structures (`plugin_data`):
//! - the data parsed from the Kotlin metadata of a class depends only on the class itself; it is
//!   created for all classes before the batches start (the order of the lazy parsing then does not
//!   matter, and no two threads parse a class of the unit at the same time),
//! - processing a class with a companion object parses the metadata of the companion again
//!   (`parseWithCompanion`), which changes the data of some methods of the class and of the
//!   companion; the processing of a call reads the data of the called method, so a class calling
//!   such a method joins the group of its class (see `LanguageChooser::shares_processing_state`),
//! - writing a class reads the changed data only for its own members (and those of its nested
//!   classes), and of other classes only the data parsed from the metadata. So, as for Java
//!   classes, every batch writes its classes as soon as it has processed them.
//!
//! One read concerns top-level classes themselves: the synthetic parameter mask of a constructor
//! invocation (`ExprUtil.getSyntheticParametersMask`) looks the constructor up in the wrapper of
//! the class if the class has one at that moment (it is processed and not yet written), and fails
//! when the constructor does not exist. That happens when the descriptor matches no constructor:
//! invalid bytecode, or the Kotlin plugin removing the `DefaultConstructorMarker` argument from a
//! super constructor call. A class invoking such a constructor joins the group of its class.

use foldhash::{HashMap, HashMapExt};
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::code::code_constants::{ACC_STATIC, ACC_SYNTHETIC, INIT_NAME};
use crate::error::{DecompError, Result};
use crate::fernflower::classes_processor::{ClassNode, NodeType};
use crate::fernflower::decompiler_context::{self, DecompilerContext};
use crate::fernflower::extern_::preferences as prefs;
use crate::ir::ctx::Ctx;
use crate::ir::NodeId;

/// The marker argument of Kotlin's default argument constructors, which the Kotlin plugin removes.
const KOTLIN_DEFAULT_CONSTRUCTOR_MARKER: &str = "Lkotlin/jvm/internal/DefaultConstructorMarker;";

/// Stack of the worker threads: deeply nested code recurses deeply (like the main thread).
const WORKER_STACK: usize = 512 * 1024 * 1024;


/// `THREADS`: the number of worker threads (`<= 0`: one per available processor).
pub fn worker_count() -> usize {
  let configured = decompiler_context::get_int_option(prefs::THREADS);
  if configured > 0 {
    configured as usize
  } else {
    std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1)
  }
}

/// Whether decompiling another top-level class may read state of `node` (see the module
/// documentation).
fn is_stateful(node: &ClassNode) -> bool {
  match node.type_ {
    NodeType::Anonymous | NodeType::Local | NodeType::Lambda => true,
    NodeType::Member => (node.access & ACC_STATIC) == 0 || (node.access & ACC_SYNTHETIC) != 0 || node.class_struct.is_synthetic(),
    // nested classes are top-level when inner classes are not decompiled or their inner class
    // attributes are missing (obfuscated code), and are still used like nested classes: synthetic
    // classes (switch maps) and classes named like nested classes
    NodeType::Root => {
      let cl = &node.class_struct;
      let simple = cl.qualified_name.rsplit('/').next().unwrap_or("");
      (node.access & ACC_SYNTHETIC) != 0 || cl.is_synthetic() || simple.contains('$')
    }
  }
}

/// The name of a class constant without array dimensions (`[Lpkg/A$1;` -> `pkg/A$1`).
fn element_class(name: &str) -> &str {
  let stripped = name.trim_start_matches('[');
  if stripped.len() != name.len() {
    stripped.strip_prefix('L').and_then(|s| s.strip_suffix(';')).unwrap_or(stripped)
  } else {
    name
  }
}

/// Union-find over node indices.
struct Groups {
  parent: Vec<usize>,
}

impl Groups {
  fn find(&mut self, mut x: usize) -> usize {
    let mut guard = 0usize;
    while let Some(&p) = self.parent.get(x) {
      if p == x {
        break;
      }
      // path halving
      let grand = self.parent.get(p).copied().unwrap_or(p);
      if let Some(slot) = self.parent.get_mut(x) {
        *slot = grand;
      }
      x = grand;
      guard += 1;
      if guard > self.parent.len() {
        break;
      }
    }
    x
  }

  fn union(&mut self, a: usize, b: usize) {
    let (ra, rb) = (self.find(a), self.find(b));
    if ra != rb {
      // the smaller index is the representative (deterministic)
      let (keep, merge) = if ra < rb { (ra, rb) } else { (rb, ra) };
      if let Some(slot) = self.parent.get_mut(merge) {
        *slot = keep;
      }
    }
  }
}

/// Splits the classes (given by their top-level class nodes) into independent groups; returns
/// the groups as ascending lists of indices into `roots`, ordered by their first index.
pub fn independent_groups(ctx: &Ctx, roots: &[Option<NodeId>], shares_state: &dyn Fn(NodeId, &str, &str) -> bool) -> Result<Vec<Vec<usize>>> {
  let mut top: Vec<usize> = Vec::with_capacity(ctx.nodes.len());
  for i in 0..ctx.nodes.len() {
    top.push(ctx.top_level_node(NodeId(i as u32))?.idx());
  }
  let top_of = |n: NodeId| top.get(n.idx()).copied();
  let mut groups = Groups { parent: (0..ctx.nodes.len()).collect() };

  for (i, node) in ctx.nodes.iter().enumerate() {
    let own = match top.get(i) {
      Some(t) => *t,
      None => continue,
    };
    let cl = &node.class_struct;
    let mut names: Vec<&str> = Vec::new();
    let class_names = cl.pool().class_names();
    names.extend(class_names.iter().map(|s| element_class(s)));
    if let Some(entries) = cl.attributes.inner_classes() {
      for e in entries {
        names.push(&e.inner_name);
        if let Some(outer) = &e.enclosing_name {
          names.push(outer);
        }
      }
    }
    if let Some(em) = cl.attributes.enclosing_method() {
      names.push(&em.class_name);
    }
    // calls of methods of classes that share processing state (see the module documentation)
    for r in cl.pool().method_refs() {
      if let Some(other) = ctx.class_node(r.class()) {
        if shares_state(other, &r.elementname, &r.descriptor) {
          if let Some(other_top) = top_of(other) {
            if other_top != own {
              groups.union(own, other_top);
            }
          }
        }
      }
    }
    // constructor invocations whose constructor may not be found (see the module documentation)
    for r in cl.pool().method_refs() {
      if &*r.elementname != INIT_NAME {
        continue;
      }
      let class_name = r.class();
      if let Some(other) = ctx.class_node(class_name) {
        let other_top = match top_of(other) {
          Some(t) => t,
          None => continue,
        };
        let target = ctx.nodes.get(other.idx()).map(|n| n.class_struct.clone());
        let unmatched = r.descriptor.contains(KOTLIN_DEFAULT_CONSTRUCTOR_MARKER)
          || target.is_some_and(|t| t.get_method(INIT_NAME, &r.descriptor).is_none());
        if other_top != own && unmatched {
          groups.union(own, other_top);
        }
      }
    }
    for name in names {
      if let Some(other) = ctx.class_node(name) {
        if let (Some(other_top), Some(other_node)) = (top_of(other), ctx.nodes.get(other.idx())) {
          if other_top != own && is_stateful(other_node) {
            groups.union(own, other_top);
          }
        }
      }
    }
    // the enclosing methods of a nested class may be in other classes
    for enclosing in &node.enclosing_classes {
      if let Some(other_top) = ctx.class_node(enclosing).and_then(top_of) {
        if other_top != own {
          groups.union(own, other_top);
        }
      }
    }
  }

  let mut by_group: HashMap<usize, usize> = HashMap::new();
  let mut result: Vec<Vec<usize>> = Vec::new();
  for (index, root) in roots.iter().enumerate() {
    match root {
      Some(r) => {
        let g = groups.find(r.idx());
        match by_group.get(&g) {
          Some(&slot) => {
            if let Some(list) = result.get_mut(slot) {
              list.push(index);
            }
          }
          None => {
            by_group.insert(g, result.len());
            result.push(vec![index]);
          }
        }
      }
      None => result.push(vec![index]),
    }
  }
  Ok(result)
}

/// Distributes the groups over `count` batches of similar weight (largest groups first, each to
/// the lightest batch). Every batch lists its classes in ascending order.
pub fn batches(groups: Vec<Vec<usize>>, weights: &[u64], count: usize) -> Vec<Vec<usize>> {
  let weight = |g: &Vec<usize>| -> u64 { g.iter().map(|i| weights.get(*i).copied().unwrap_or(1)).sum() };
  let mut weighted: Vec<(u64, Vec<usize>)> = groups.into_iter().map(|g| (weight(&g), g)).collect();
  // heaviest first; ties by first class (deterministic)
  weighted.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.first().cmp(&b.1.first())));
  let count = count.max(1).min(weighted.len().max(1));
  let mut result: Vec<(u64, Vec<usize>)> = (0..count).map(|_| (0, Vec::new())).collect();
  // the lightest batch first (of equally light ones the first)
  let mut lightest: BinaryHeap<Reverse<(u64, usize)>> = (0..count).map(|i| Reverse((0u64, i))).collect();
  for (w, g) in weighted {
    let slot = lightest.pop().map(|Reverse((_, i))| i).unwrap_or(0);
    if let Some(b) = result.get_mut(slot) {
      b.0 += w;
      b.1.extend(g);
      lightest.push(Reverse((b.0, slot)));
    }
  }
  let mut out: Vec<Vec<usize>> = result.into_iter().map(|(_, mut b)| {
    b.sort_unstable();
    b
  }).filter(|b| !b.is_empty()).collect();
  // heaviest batches first, so they start early
  out.sort_by_key(|b| std::cmp::Reverse(b.iter().map(|i| weights.get(*i).copied().unwrap_or(1)).sum::<u64>()));
  out
}

/// Runs `work` for every batch on `threads` worker threads and hands what every batch returns to
/// `consume`, on the calling thread, as soon as the batch is done (in the order the batches are
/// finished). A failed batch (or a failure of `consume`) stops the remaining ones and its error
/// is returned. Every thread creates its state with `init` once and hands it to `work` with every
/// batch.
pub fn run<S, T: Send>(
  threads: usize,
  batches: &[Vec<usize>],
  context: &Arc<DecompilerContext>,
  init: impl Fn() -> S + Sync,
  work: impl Fn(&mut S, &[usize]) -> Result<Vec<T>> + Sync,
  mut consume: impl FnMut(Vec<T>) -> Result<()>,
) -> Result<()> {
  let next = AtomicUsize::new(0);
  let failed = AtomicBool::new(false);
  let failure: Mutex<Option<DecompError>> = Mutex::new(None);
  let record_failure = |e: DecompError| {
    failed.store(true, Ordering::SeqCst);
    if let Ok(mut f) = failure.lock() {
      if f.is_none() {
        *f = Some(e);
      }
    }
  };
  let (init, work, next, failed_flag) = (&init, &work, &next, &failed);

  std::thread::scope(|scope| {
    let (sender, receiver) = std::sync::mpsc::channel::<Vec<T>>();
    for _ in 0..threads.min(batches.len()).max(1) {
      let sender = sender.clone();
      let spawned = std::thread::Builder::new().name("rustflower-worker".to_string()).stack_size(WORKER_STACK).spawn_scoped(scope, move || {
        decompiler_context::set_current_context(Some(context.clone()));
        let mut state = init();
        while !failed_flag.load(Ordering::SeqCst) {
          let i = next.fetch_add(1, Ordering::SeqCst);
          let batch = match batches.get(i) {
            Some(b) => b,
            None => break,
          };
          match work(&mut state, batch) {
            Ok(out) => {
              // (the receiver lives until all workers are done)
              let _ = sender.send(out);
            }
            Err(e) => record_failure(e),
          }
        }
        drop(state);
        decompiler_context::set_current_context(None);
      });
      if let Err(e) = spawned {
        record_failure(DecompError::from(e));
      }
    }
    // the results as the batches are done, until all workers have finished
    drop(sender);
    for out in receiver {
      if failed_flag.load(Ordering::SeqCst) {
        continue;
      }
      if let Err(e) = consume(out) {
        record_failure(e);
      }
    }
  });

  match failure.into_inner() {
    Ok(Some(e)) => Err(e),
    Ok(None) => Ok(()),
    Err(_) => Err(DecompError::illegal_state("a worker thread failed")),
  }
}
