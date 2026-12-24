use super::*;
use crate::modules::decompiler::exps::constructors::{new_assignment, new_const_int, new_var};
use crate::modules::decompiler::flow::direct_graph::{DirectEdge, ExprListRef};
use crate::modules::decompiler::stats::{Statement, StatementType};

fn block(ctx: &mut Ctx, ssa: &mut SFormsConstructor, id: i32, expr: ExprId) -> Result<DNodeId> {
  let stat = ctx.arena.add_stat(Statement::new(StatementType::Sequence, id, StatKind::Sequence));
  let node = ssa.dgraph.create_node(ctx, DirectNodeType::Direct, stat, None)?;
  ssa.dgraph.node_mut(node)?.exprents = ExprListRef::Own(vec![expr]);
  ssa.dgraph.nodes.push(node);
  Ok(node)
}

fn write(ctx: &mut Ctx, value: i32) -> Result<ExprId> {
  let dest = new_var(ctx, 0, None, None, None);
  let src = new_const_int(ctx, value, false, None)?;
  Ok(new_assignment(ctx, dest, src, None, None))
}

#[derive(Clone, Copy)]
enum Shape {
  Join,
  Loop,
  SharedRead,
  Handler,
}

// A loop header first sees the entry write, then a second version from the back edge.
// The SSAU header keeps its output version but must refresh its live map and phi inputs.
fn run(mut ssa: SFormsConstructor, shape: Shape) -> Result<(SFormsConstructor, VarVersionPair, VarVersionPair)> {
  let mut ctx = Ctx::new();
  let init = write(&mut ctx, 0)?;
  let cond = new_var(&mut ctx, 0, None, None, None);
  let step = write(&mut ctx, 1)?;
  let use_x = if matches!(shape, Shape::SharedRead) { cond } else { new_var(&mut ctx, 0, None, None, None) };
  let entry = block(&mut ctx, &mut ssa, 0, init)?;
  let head = block(&mut ctx, &mut ssa, 1, cond)?;
  let body = block(&mut ctx, &mut ssa, 2, step)?;
  let other = if matches!(shape, Shape::Join) {
    let alt = write(&mut ctx, 2)?;
    Some(block(&mut ctx, &mut ssa, 3, alt)?)
  } else {
    None
  };
  let exit = block(&mut ctx, &mut ssa, 4, use_x)?;
  let graph = &mut ssa.dgraph;
  graph.first = Some(entry);
  graph.add_successor(DirectEdge::of(entry, head))?;
  graph.add_successor(DirectEdge::of(head, body))?;
  if let Some(other) = other {
    // Acyclic three-way join. The initial live map contains a shared version set.
    graph.add_successor(DirectEdge::of(head, other))?;
    graph.add_successor(DirectEdge::of(body, exit))?;
    graph.add_successor(DirectEdge::of(other, exit))?;
  } else {
    graph.add_successor(DirectEdge::of(body, head))?;
  }
  graph.add_successor(match shape {
    Shape::Join | Shape::Loop => DirectEdge::of(head, exit),
    Shape::SharedRead => DirectEdge::of(body, exit),
    Shape::Handler => DirectEdge::exception(body, exit),
  })?;
  ssa.propagate(&mut ctx)?;
  Ok((ssa, var_pair(&ctx, cond)?, var_pair(&ctx, use_x)?))
}

#[test]
fn back_edge_reaches_later_nodes_in_the_same_sweep() -> Result<()> {
  let (full, cond, exit) = run(SFormsConstructor::new_ssa(), Shape::Loop)?;
  let (fast, cond_fast, exit_fast) = run(SFormsConstructor::new_ssa().without_read_counts(), Shape::Loop)?;
  assert_eq!(cond, exit);
  assert_eq!((cond_fast, exit_fast), (cond, exit));
  assert_eq!(full.get_read_count(VarVersionPair::new(0, 1)), 2);
  assert_eq!(full.get_read_count(cond), 2);
  assert_eq!(fast.ssa()?.phi, full.ssa()?.phi);
  assert_eq!(fast.ssa()?.phi.get(&cond), Some(&[1, 2].into_iter().collect()));
  Ok(())
}

#[test]
fn incremental_ssau_matches_full_sweeps_including_live_maps() -> Result<()> {
  for shape in [Shape::Join, Shape::Loop, Shape::SharedRead, Shape::Handler] {
    let (full, cond, exit) = run(SFormsConstructor::new_ssau(), shape)?;
    let (fast, cond_fast, exit_fast) = run(SFormsConstructor::new_ssau().without_read_counts(), shape)?;
    assert_eq!((cond_fast, exit_fast), (cond, exit));
    let expected = &full.ssau()?.ssu_versions;
    let actual = &fast.ssau()?.ssu_versions;
    assert_eq!(actual.nodes, expected.nodes);
    for &id in expected.nodes.values() {
      let a = actual.node(id)?;
      let b = expected.node(id)?;
      assert_eq!(a.live, b.live);
      assert_eq!(a.state, b.state);
      assert_eq!(a.predecessors, b.predecessors);
      assert_eq!(a.successors, b.successors);
    }
    if matches!(shape, Shape::Loop) {
      let live = actual.get_node(cond)?.live.as_ref().and_then(|m| m.get(0));
      assert_eq!(live, Some(&[1, 3].into_iter().collect()));
    } else if matches!(shape, Shape::Join) {
      let live = actual.get_node(exit)?.live.as_ref().and_then(|m| m.get(0));
      assert_eq!(live, Some(&[2, 3, 4].into_iter().collect()));
    }
  }
  Ok(())
}
