//! Port of `TryHelper`: try-with-resources creation and merging of nested trys.

use std::sync::Arc;

use crate::util::IndexSet;

use crate::error::{DecompError, Result};
use crate::ir::ctx::Ctx;
use crate::ir::{EdgeId, StatId};
use crate::modules::decompiler::sequence_helper;
use crate::modules::decompiler::stats::StatementType;
use crate::modules::decompiler::try_with_resources_processor;
use crate::structs::struct_class::StructClass;
use crate::util::depth;

/// `enhanceTryStats(root, cl)`
pub fn enhance_try_stats(ctx: &mut Ctx, root: StatId, cl: &Arc<StructClass>) -> Result<bool> {
  let mut ret = make_try_with_resource_rec(ctx, cl, root)?;

  if ret {
    sequence_helper::condense_sequences(ctx, root)?;
  }

  if merge_trys(ctx, root)? {
    sequence_helper::condense_sequences(ctx, root)?;
    ret = true;
  }
  Ok(ret)
}

fn make_try_with_resource_rec(ctx: &mut Ctx, cl: &Arc<StructClass>, stat: StatId) -> Result<bool> {
  let _g = depth::guard()?;
  let mut ret = false;

  let t = ctx.s(stat)?.type_;
  if cl.get_version().has_new_try_with_resources() && t == StatementType::TryCatch {
    if try_with_resources_processor::make_try_with_resource_j11(ctx, stat)? {
      ret = true;
    }
  } else if t == StatementType::CatchAll && ctx.s(stat)?.as_catch_all().map(|d| d.is_finally).unwrap_or(false) {
    if try_with_resources_processor::make_try_with_resource(ctx, stat)? {
      ret = true;
    }
  }

  for st in ctx.stats_of(stat)? {
    if make_try_with_resource_rec(ctx, cl, st)? {
      ret = true;
    }
  }
  Ok(ret)
}

fn merge_trys(ctx: &mut Ctx, root: StatId) -> Result<bool> {
  let _g = depth::guard()?;
  let mut ret = false;

  if ctx.s(root)?.type_ == StatementType::TryCatch && merge_try(ctx, root)? {
    ret = true;
  }

  for stat in ctx.stats_of(root)? {
    ret |= merge_trys(ctx, stat)?;
  }
  Ok(ret)
}

/// J11+: merges try with resource statements that are nested within each other, as well as try
/// with resources statements nested in a normal try.
fn merge_try(ctx: &mut Ctx, stat: StatId) -> Result<bool> {
  if ctx.s(stat)?.stats.is_empty() {
    return Ok(false);
  }

  // Get the statement inside of the current try
  let mut inner = *ctx.s(stat)?.stats.at(0)?;

  // If the inside is a sequence, check the first of the sequence, which can happen for J8 try with resources due to
  // finally return behavior. Don't do this if there are non-exit breaks coming out of the statement.
  let mut edges: IndexSet<EdgeId> = IndexSet::default();
  try_with_resources_processor::find_edges_leaving(ctx, stat, inner, &mut edges)?;
  let mut parent = stat;
  if ctx.s(inner)?.type_ == StatementType::Sequence && edges.is_empty() {
    parent = inner;
    inner = *ctx.s(inner)?.stats.at(0)?;
  }

  // Check if the inner statement is a try statement
  let resources = match ctx.s(inner)?.as_catch() {
    Some(d) if ctx.s(inner)?.type_ == StatementType::TryCatch => d.resources.clone(),
    _ => return Ok(false),
  };

  // Filter on try with resources statements; only merge try statements without catches, otherwise we might produce invalid code
  if resources.is_empty() || ctx.s(inner)?.stats.len() != 1 {
    return Ok(false);
  }

  // Set the outer try to be resources, and initialize
  let inner_defs = ctx.s(inner)?.var_definitions.clone();
  {
    let d = ctx.sm(stat)?.as_catch_mut().ok_or_else(|| DecompError::class_cast("not a CatchStatement"))?;
    d.resources.extend(resources);
  }
  ctx.sm(stat)?.var_definitions.extend(inner_defs);

  // Get inner block of inner try stat
  let inner_block = *ctx.s(inner)?.stats.at(0)?;

  // Remove successors as the replaceStatement call will add the appropriate successor
  let inner_edges = ctx.get_all_successor_edges(inner)?;
  for succ in ctx.get_all_successor_edges(inner_block)? {
    let dest = ctx.edge(succ)?.destination;
    let mut found = false;
    for inner_edge in &inner_edges {
      if ctx.edge(*inner_edge)?.destination == dest {
        found = true;
        break;
      }
    }

    if found {
      ctx.remove_successor(inner_block, succ)?;
    }
  }

  // Replace the inner try statement with the block inside
  ctx.replace_statement(parent, inner, inner_block)?;
  Ok(true)
}
