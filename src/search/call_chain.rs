use std::collections::hash_map::Entry;
use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::sync::Arc;

use foldhash::fast::RandomState;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use crate::DecompError;

use super::flat::ReferenceHit;
use super::hierarchy::Hierarchy;
use super::method_query::MethodSearch;
use super::model::{DescriptorMatch, ReferencedTarget, Result, Target, METHOD};

#[derive(Deserialize)]
#[cfg_attr(feature = "search-mcp", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct FindCallChains {
  /// Optional start method, named on its declaring class. Omit it to collect reverse paths ending at `to` from any caller.
  pub from: Option<MethodSearch>,
  /// Required end method. Example `{"symbol":"com.example.Child.run()V"}`. Use the complete JVM descriptor to select one overload.
  pub to: MethodSearch,
  /// Include possible virtual and interface dispatch through the loaded hierarchy. Defaults to false for direct operand matching.
  /// Set true when the named method is inherited or called through a superclass or an interface.
  #[serde(default)]
  pub polymorphic: bool,
  /// Maximum number of hops per path, from 1 to 64. Defaults to 8. Use 1 to return only immediate callers of `to`.
  #[serde(default = "default_depth")]
  pub(super) max_depth: usize,
  /// Positive maximum number of returned paths in shortest-first order. Omit for no count limit. Depth and expansion bounds still apply.
  pub(super) max_paths: Option<NonZeroUsize>,
  /// Budget for partial paths retained for further expansion, from 1 to 4096. Defaults to 128.
  /// `truncated=true` indicates that a path count or expansion bound was reached.
  #[serde(default = "default_expansions")]
  pub(super) max_expansions: usize,
}

pub(super) fn default_depth() -> usize {
  8
}

pub(super) fn default_expansions() -> usize {
  128
}

#[derive(Serialize)]
pub struct CallChains {
  pub hits: usize,
  /// The search stopped at the path limit or discarded branches at the expansion limit.
  pub truncated: bool,
  pub results: Vec<Vec<Arc<CallStep>>>,
}

#[derive(PartialEq, Eq, Hash, Serialize)]
pub(super) struct CallMethod {
  pub(super) owner: String,
  pub(super) name: String,
  pub(super) descriptor: String,
  #[serde(flatten)]
  pub(super) location: Option<CallLocation>,
}

impl CallMethod {
  fn symbol(&self) -> Target<'_> {
    Target { kind: METHOD, owner: &self.owner, name: &self.name, descriptor: &self.descriptor }
  }

  fn search(&self) -> MethodSearch {
    MethodSearch::exact(&self.owner, &self.name, &self.descriptor)
  }
}

#[derive(PartialEq, Eq, Hash, Serialize)]
pub(super) struct CallLocation {
  pub(super) jar: usize,
  pub(super) entry: String,
}

impl From<(usize, &str)> for CallLocation {
  fn from((jar, entry): (usize, &str)) -> Self {
    Self { jar, entry: entry.to_owned() }
  }
}

#[derive(Serialize)]
pub struct CallStep {
  pub(super) caller: Arc<CallMethod>,
  pub(super) callee: Arc<CallMethod>,
  pub(super) sites: Vec<CallSite>,
}

#[derive(Serialize)]
pub(super) struct CallSite {
  pub(super) pc: i32,
  pub(super) opcode: i32,
  pub(super) via_hierarchy: bool,
  pub(super) target: Arc<ReferencedTarget>,
}

pub(super) fn group_calls<'a>(
  hits: &[ReferenceHit<'_>],
  target: Target<'_>,
  hierarchy: &Hierarchy,
  polymorphic: bool,
  class_name: impl Fn(usize, u32) -> Option<&'a str>,
) -> Vec<Arc<CallStep>> {
  let mut calls = IndexMap::with_hasher(RandomState::default());
  let mut callees = HashMap::with_hasher(RandomState::default());
  let mut current_class = None;
  let mut current_owner = None;
  for hit in hits {
    let ReferenceHit { jar, entry, name, descriptor, pc, opcode, via_hierarchy, target: operand, class_id, .. } = hit;
    // Use the same classpath precedence as hierarchy queries. A shadowed body
    // must not supply an edge that could be followed from the active class.
    let class = (*jar, *class_id);
    if current_class != Some(class) {
      current_class = Some(class);
      current_owner = class_name(*jar, *class_id).filter(|owner| hierarchy.is_active_call_site(owner, *jar, *class_id, entry));
    }
    let Some(owner) = current_owner else { continue };
    let ReferencedTarget::Method { descriptor: callee_descriptor, .. } = operand.as_ref() else {
      continue;
    };
    let key = (*jar, *entry, *name, *descriptor, callee_descriptor.as_str());
    let step = calls.entry(key).or_insert_with(|| {
      // Every incoming edge with this descriptor has the same callee.
      let callee = callees.entry(callee_descriptor.as_str()).or_insert_with(|| {
        let mut callee_owner = target.owner;
        if polymorphic {
          callee_owner = hierarchy.resolved_method_owner(target.owner, target.name, callee_descriptor).unwrap_or(callee_owner);
        }
        Arc::new(CallMethod {
          owner: callee_owner.to_owned(),
          name: target.name.to_owned(),
          descriptor: callee_descriptor.clone(),
          location: hierarchy.method_location(callee_owner, target.name, callee_descriptor).map(Into::into),
        })
      });
      CallStep {
        caller: Arc::new(CallMethod {
          owner: owner.to_owned(),
          name: (*name).to_owned(),
          descriptor: (*descriptor).to_owned(),
          location: Some((*jar, *entry).into()),
        }),
        callee: Arc::clone(callee),
        sites: Vec::new(),
      }
    });
    step.sites.push(CallSite { pc: *pc, opcode: *opcode, via_hierarchy: *via_hierarchy, target: operand.clone() });
  }
  calls.into_values().map(Arc::new).collect()
}

struct Pending {
  first: Option<Arc<CallStep>>,
  tail: Option<usize>,
  depth: usize,
}

fn tail_steps(pending: &[Pending], index: usize) -> impl Iterator<Item = &Arc<CallStep>> {
  std::iter::successors(pending.get(index), |step| pending.get(step.tail?)).filter_map(|step| step.first.as_ref())
}

pub fn find(options: FindCallChains, mut callers: impl FnMut(MethodSearch) -> Result<Vec<Arc<CallStep>>>) -> Result<CallChains> {
  for (label, value, max) in [("max_depth", options.max_depth, 64), ("max_expansions", options.max_expansions, 4096)] {
    if !(1..=max).contains(&value) {
      return Err(DecompError::illegal_argument(format!("{label} must be in 1..={max}")).into());
    }
  }

  let from = options.from.as_ref().map(MethodSearch::reference);
  // The destination lookup can match several overloads. Later lookups are exact.
  let destination_callers = callers(options.to)?;
  let mut pending = vec![Pending { first: None, tail: None, depth: 0 }];
  let mut cache: HashMap<_, Vec<_>, _> = HashMap::with_hasher(RandomState::default());
  let mut results = Vec::new();
  let mut truncated = false;
  let mut index = 0;
  'search: while let Some(current) = pending.get(index) {
    let depth = current.depth + 1;
    let caller_steps: &[Arc<CallStep>] = if let Some(first) = &current.first {
      match cache.entry(first.caller.clone()) {
        Entry::Occupied(entry) => entry.into_mut(),
        Entry::Vacant(entry) => entry.insert(callers(first.caller.search())?),
      }
    } else {
      &destination_callers
    };
    for step in caller_steps {
      let symbol = step.caller.symbol();
      let repeated = symbol == step.callee.symbol() || tail_steps(&pending, index).any(|next| next.callee.symbol() == symbol);
      // Show a direct self-call once in reverse mode, and never expand a cycle.
      if repeated && (from.is_some() || depth != 1) {
        continue;
      }
      if from.is_none_or(|entry| entry.matches(symbol)) {
        let chain = std::iter::once(step.clone()).chain(tail_steps(&pending, index).cloned()).collect();
        results.push(chain);
        if options.max_paths.is_some_and(|max| results.len() == max.get()) {
          truncated = true;
          break 'search;
        }
        if from.is_some_and(|entry| entry.descriptor_match == DescriptorMatch::Exact) {
          continue;
        }
      }
      if !repeated && depth < options.max_depth {
        if pending.len() < options.max_expansions {
          pending.push(Pending { first: Some(step.clone()), tail: Some(index), depth });
        } else {
          truncated = true;
        }
      }
    }
    index += 1;
  }
  Ok(CallChains { hits: results.len(), truncated, results })
}
