use rustflower::ir::ctx::Ctx;
use rustflower::ir::StatId;
use rustflower::modules::decompiler::dec_helper::{check_statement_exceptions, get_unique_pred_exceptions, is_choice_statement};
use rustflower::modules::decompiler::decompose::strong_connectivity_helper::{components, get_exit_reps};
use rustflower::modules::decompiler::stat_edge::{StatEdge, TYPE_REGULAR};
use rustflower::modules::decompiler::stats::{StatKind, Statement, StatementType};
use rustflower::Result;

fn graph() -> (Ctx, StatId, [StatId; 4]) {
  let mut ctx = Ctx::new();
  let nodes = std::array::from_fn(|i| ctx.arena.add_stat(Statement::new(StatementType::Sequence, i as i32, StatKind::Sequence)));
  let mut general = Statement::new(StatementType::General, 4, StatKind::General { placeholder: false });
  general.first = nodes.first().copied();
  for (i, &node) in nodes.iter().enumerate() {
    general.stats.add_with_key(node, i as i32);
  }
  let region = ctx.arena.add_stat(general);
  (ctx, region, nodes)
}

#[test]
fn cycles_keep_the_original_root_and_exit_order() -> Result<()> {
  let (mut ctx, region, [a, b, c, d]) = graph();
  for (from, to) in [(a, b), (b, a), (c, c), (d, d)] {
    ctx.add_new_successor(from, StatEdge::new(TYPE_REGULAR, from, to))?;
  }
  // The original traversal enters a root a second time on its first back edge.
  let parts = components(&ctx, region)?;
  assert_eq!(parts, [vec![a, b], vec![c], vec![c], vec![d], vec![d]]);
  let exits = get_exit_reps(&ctx, &parts)?;
  assert_eq!(exits, [a, c, c, d, d]);
  assert_eq!(ctx.get_post_reverse_post_order_list(region, Some(exits))?, [d, c, a, b]);
  assert_eq!(ctx.get_post_reverse_post_order_list(region, None)?, [d, c, a, b]);
  Ok(())
}

#[test]
fn exception_edges_distinguish_shared_handlers_from_external_entries() -> Result<()> {
  let (mut ctx, region, [a, b, handler, other]) = graph();
  ctx.add_new_successor(a, StatEdge::new(TYPE_REGULAR, a, b))?;
  assert!(check_statement_exceptions(&ctx, &[a, b])?);
  ctx.add_new_successor(a, StatEdge::exception(a, handler, None))?;
  assert!(!check_statement_exceptions(&ctx, &[a, b])?);
  assert!(get_unique_pred_exceptions(&ctx, a)?.contains(&handler));
  ctx.add_new_successor(b, StatEdge::exception(b, handler, None))?;
  assert!(check_statement_exceptions(&ctx, &[a, b])?);
  assert!(get_unique_pred_exceptions(&ctx, a)?.is_empty());
  assert!(!check_statement_exceptions(&ctx, &[other, handler])?);
  assert_eq!(ctx.get_post_reverse_post_order_list(region, None)?, [other, handler, b, a]);
  Ok(())
}

#[test]
fn branch_predecessors_are_distinct_and_self_loops_rejected() -> Result<()> {
  let (mut ctx, _, [head, a, b, join]) = graph();
  for (from, to) in [(head, a), (head, b), (a, join), (b, join)] {
    ctx.add_new_successor(from, StatEdge::new(TYPE_REGULAR, from, to))?;
  }
  let mut order = Vec::new();
  assert!(is_choice_statement(&ctx, head, &mut order)?);
  assert_eq!(order, [Some(join), Some(a), Some(b), Some(head)]);
  ctx.add_new_successor(b, StatEdge::new(TYPE_REGULAR, b, b))?;
  assert!(!is_choice_statement(&ctx, head, &mut order)?);
  Ok(())
}
