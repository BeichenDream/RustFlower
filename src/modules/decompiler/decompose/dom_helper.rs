//! Port of `DomHelper`: builds the statement tree of a method from its control flow graph.

use std::collections::VecDeque;
use foldhash::{HashMap, HashMapExt, HashSet, HashSetExt};
use std::sync::Arc;

use crate::util::{IndexMap, IndexSet};

use crate::code::cfg::basic_block;
use crate::code::cfg::control_flow_graph::ControlFlowGraph;
use crate::error::{DecompError, Result};
use crate::fernflower::decompiler_context;
use crate::fernflower::extern_::logger::Severity;
use crate::ir::ctx::Ctx;
use crate::ir::{EdgeId, StatId};
use crate::modules::decompiler::decompose::fast_extended_postdominance_helper;
use crate::modules::decompiler::decompose::strong_connectivity_helper;
use crate::modules::decompiler::deobfuscator::irreducible_cfg_deobfuscator;
use crate::modules::decompiler::label_helper;
use crate::modules::decompiler::sequence_helper;
use crate::modules::decompiler::stat_edge::{StatEdge, TYPE_BREAK, TYPE_CONTINUE, TYPE_EXCEPTION, TYPE_FINALLYEXIT, TYPE_REGULAR};
use crate::modules::decompiler::stats::{EdgeDirection, StatKind, StatementType, STATEDGE_DIRECT_ALL};
use crate::structs::struct_class::StructMethod;
use crate::util::depth;
use crate::util::fixed_set::{FixedSet, Universe};
use crate::util::vbstyle::VBStyleCollection;

/// Extended postdominators: statement id -> ordered set of postdominator ids.
pub type ExtPostMap = IndexMap<i32, IndexSet<i32>>;

fn graph_to_statement(ctx: &mut Ctx, graph: &ControlFlowGraph, mt: &Arc<StructMethod>) -> Result<StatId> {
  let mut stats: VBStyleCollection<StatId, i32> = VBStyleCollection::new();
  let blocks = graph.block_ids();

  for block in &blocks {
    let st = ctx.new_basic_block_statement(*block)?;
    let id = ctx.block(*block)?.id;
    stats.add_with_key(st, id);
  }

  let firstblock = graph.first;
  let first_id = ctx.block(firstblock)?.id;
  // head statement
  let firstst = *stats.get_with_key(&first_id).ok_or_else(|| DecompError::null("first block has no statement"))?;
  // dummy exit statement
  let dummyexit = ctx.new_dummy_exit()?;

  // multiple basic blocks or an infinite loop of one block
  if !(stats.len() > 1 || basic_block::is_successor(&ctx.arena, firstblock, firstblock)?) {
    // one straightforward basic block
    let root = ctx.new_root(firstst, dummyexit, Arc::clone(mt))?;
    ctx.add_new_successor(firstst, StatEdge::with_closure(TYPE_BREAK, firstst, dummyexit, Some(root)))?;
    return Ok(root);
  }

  let general = ctx.new_general(firstst, stats.as_slice(), None)?;

  let last_id = ctx.block(graph.last)?.id;
  for block in &blocks {
    let bid = ctx.block(*block)?.id;
    let stat = *stats.get_with_key(&bid).ok_or_else(|| DecompError::null("block has no statement"))?;

    let succs = ctx.block(*block)?.succs.clone();
    for succ in succs {
      let sid = ctx.block(succ)?.id;
      let mut stsucc = stats.get_with_key(&sid).copied();

      let type_ = if stsucc == Some(firstst) {
        stsucc = Some(general);
        TYPE_CONTINUE
      } else if graph.finally_exits.contains(block) {
        stsucc = Some(dummyexit);
        TYPE_FINALLYEXIT
      } else if sid == last_id {
        stsucc = Some(dummyexit);
        TYPE_BREAK
      } else {
        TYPE_REGULAR
      };

      let stsucc = stsucc.ok_or_else(|| DecompError::null(format!("successor block {} has no statement", sid)))?;
      let closure = if type_ == TYPE_REGULAR { None } else { Some(general) };
      ctx.add_new_successor(stat, StatEdge::with_closure(type_, stat, stsucc, closure))?;
    }

    // exceptions edges
    let succ_exceptions = ctx.block(*block)?.succ_exceptions.clone();
    for succex in succ_exceptions {
      let exid = ctx.block(succex)?.id;
      let stsuccex = *stats.get_with_key(&exid).ok_or_else(|| DecompError::null("handler block has no statement"))?;

      let range = graph
        .get_exception_range(succex, *block)
        .ok_or_else(|| DecompError::null("exception range not found"))?;
      if !range.is_circular() {
        let types = range.exception_types.clone();
        ctx.add_new_successor(stat, StatEdge::exception(stat, stsuccex, types.as_ref()))?;
      }
    }
  }

  let set = ctx.build_continue_set(general)?;
  ctx.sm(general)?.continue_set = set.into();
  ctx.build_monitor_flags(general)?;
  ctx.new_root(general, dummyexit, Arc::clone(mt))
}

/// `calcPostDominators(general)`: postdominator lists of the children of a general statement.
pub fn calc_post_dominators(ctx: &mut Ctx, general: StatId) -> Result<VBStyleCollection<Vec<i32>, i32>> {
  let mut lists: HashMap<StatId, FixedSet<StatId>> = HashMap::new();

  // Calculate strong connectivity
  let components = strong_connectivity_helper::components(ctx, general)?;
  let exits = strong_connectivity_helper::get_exit_reps(ctx, &components)?;
  let lst_stats = ctx.get_post_reverse_post_order_list(general, Some(exits))?;

  let universe = Universe::new(lst_stats.iter().copied());

  let mut set_flag_nodes = universe.full_set();
  let init_set = universe.full_set();

  for component in &components {
    let tmp_set = if strong_connectivity_helper::is_exit_component(ctx, component)? {
      let mut s = universe.empty_set();
      for st in component {
        s.add(*st)?;
      }
      s
    } else {
      init_set.clone()
    };

    for stat in component {
      lists.insert(*stat, tmp_set.clone());
    }
  }

  let limit = lst_stats.len() * lst_stats.len() + 16;
  let mut rounds = 0usize;
  loop {
    for stat in &lst_stats {
      if !set_flag_nodes.contains(*stat)? {
        continue;
      }
      set_flag_nodes.remove(*stat)?;

      let mut doms_succs = universe.empty_set();
      let successors = ctx.get_neighbours(*stat, TYPE_REGULAR, EdgeDirection::Forward)?;

      for (j, succ) in successors.iter().enumerate() {
        let succlst = lists.get(succ).ok_or_else(|| DecompError::null("successor without postdominator set"))?;
        if j == 0 {
          // Union the sets as it is empty at this point
          doms_succs.union_with(succlst);
        } else {
          doms_succs.intersect_with(succlst);
        }
      }

      if !doms_succs.contains(*stat)? {
        doms_succs.add(*stat)?;
      }

      if lists.get(stat) != Some(&doms_succs) {
        lists.insert(*stat, doms_succs);

        for pred in ctx.get_neighbours(*stat, TYPE_REGULAR, EdgeDirection::Backward)? {
          set_flag_nodes.add(pred)?;
        }
      }
    }

    if set_flag_nodes.is_empty() {
      break;
    }
    rounds += 1;
    if rounds > limit {
      return Err(DecompError::illegal_state("postdominator computation does not converge"));
    }
  }

  let mut post_dominators: VBStyleCollection<Vec<i32>, i32> = VBStyleCollection::new();

  let first = ctx.first(general)?;
  let lst_rev_post = ctx.get_reverse_post_order_list(first)?; // sort order crucial!

  let mut map_sort_order: HashMap<i32, usize> = HashMap::new();
  for (i, st) in lst_rev_post.iter().enumerate() {
    map_sort_order.insert(ctx.s(*st)?.id, i);
  }

  for st in &lst_stats {
    let mut lst_posts: Vec<i32> = Vec::new();
    let set = lists.get(st).ok_or_else(|| DecompError::null("statement without postdominator set"))?;
    for stt in set.iter() {
      lst_posts.push(ctx.s(stt)?.id);
    }

    // The postdom list for this statement must be sorted based on the post reverse postorder of the general statement that it's contained in
    if lst_posts.len() > 1 {
      let mut keyed = Vec::with_capacity(lst_posts.len());
      for p in &lst_posts {
        let order = *map_sort_order.get(p).ok_or_else(|| DecompError::null("statement missing from reverse post order"))?;
        keyed.push((order, *p));
      }
      keyed.sort_by_key(|(o, _)| *o);
      lst_posts = keyed.into_iter().map(|(_, p)| p).collect();
    }

    // After sorting, ensure that the statement that owns this postdominance list comes last, if it comes first.
    let st_id = ctx.s(*st)?.id;
    if lst_posts.len() > 1 && lst_posts.first() == Some(&st_id) {
      let f = lst_posts.remove(0);
      lst_posts.push(f);
    }

    post_dominators.add_with_key(lst_posts, st_id);
  }

  Ok(post_dominators)
}

thread_local! {
  /// Why a statement of the method parsed on this thread couldn't be decomposed, last (see
  /// [`process_statement`]): it says why the method couldn't be parsed.
  static DECOMPOSE_FAILURE: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
}

/// Notes why a statement couldn't be decomposed (see [`DECOMPOSE_FAILURE`]).
fn note_decompose_failure(reason: &'static str) {
  let _ = DECOMPOSE_FAILURE.try_with(|f| f.set(Some(reason)));
}

/// `parseGraph(graph, mt, iteration)`
pub fn parse_graph(ctx: &mut Ctx, graph: &ControlFlowGraph, mt: &Arc<StructMethod>, _iteration: i32) -> Result<StatId> {
  let root = graph_to_statement(ctx, graph, mt)?;
  root_add_graph_comments(ctx, root, graph)?;

  let mut map_ext_post: ExtPostMap = IndexMap::default();
  let _ = DECOMPOSE_FAILURE.try_with(|f| f.set(None));
  if !process_statement(ctx, root, root, &mut map_ext_post)? {
    // the error says why, if a statement couldn't be decomposed
    return Err(DecompError::runtime(match DECOMPOSE_FAILURE.try_with(|f| f.take()).ok().flatten() {
      Some(reason) => format!("parsing failure! ({})", reason),
      None => "parsing failure!".to_string(),
    }));
  }

  label_helper::low_continue_labels(ctx, root, &mut IndexSet::default())?;

  sequence_helper::condense_sequences(ctx, root)?;
  ctx.build_monitor_flags(root)?;

  // build synchronized statements
  build_synchronized(ctx, root)?;

  Ok(root)
}

/// `RootStatement.addComments(graph)`
fn root_add_graph_comments(ctx: &mut Ctx, root: StatId, graph: &ControlFlowGraph) -> Result<()> {
  if let Some(lines) = &graph.comment_lines {
    for s in lines {
      ctx.root_add_comment(root, s, false)?;
    }
  }
  if graph.add_error_comment {
    if let Some(r) = ctx.sm(root)?.as_root_mut() {
      r.add_error_comment = true;
    }
  }
  Ok(())
}

/// `RootStatement.addComments(oldRoot)`
pub fn root_add_root_comments(ctx: &mut Ctx, root: StatId, old_root: StatId) -> Result<()> {
  let (lines, err) = match ctx.s(old_root)?.as_root() {
    Some(r) => (r.comment_lines.clone(), r.add_error_comment),
    None => return Ok(()),
  };
  if let Some(lines) = lines {
    for s in &lines {
      ctx.root_add_comment(root, s, false)?;
    }
  }
  if err {
    if let Some(r) = ctx.sm(root)?.as_root_mut() {
      r.add_error_comment = true;
    }
  }
  Ok(())
}

/// `removeSynchronizedHandler(stat)`
pub fn remove_synchronized_handler(ctx: &mut Ctx, stat: StatId) -> Result<bool> {
  let _g = depth::guard()?;
  let mut res = false;

  for st in ctx.stats_of(stat)? {
    res |= remove_synchronized_handler(ctx, st)?;
  }

  if ctx.s(stat)?.type_ == StatementType::Synchronized {
    // SynchronizedStatement.removeExc()
    let exc = *ctx.s(stat)?.stats.at(2)?;
    sequence_helper::destroy_statement_content(ctx, exc, true)?;
    let id = ctx.s(exc)?.id;
    ctx.sm(stat)?.stats.remove_with_key(&id);
    res = true;
  }

  Ok(res)
}

/// `buildSynchronized(stat)`
pub fn build_synchronized(ctx: &mut Ctx, stat: StatId) -> Result<bool> {
  let _g = depth::guard()?;
  let mut res = false;
  for st in ctx.stats_of(stat)? {
    res |= build_synchronized(ctx, st)?;
  }

  if ctx.s(stat)?.type_ == StatementType::Sequence {
    loop {
      let mut found = false;

      let lst = ctx.stats_of(stat)?;
      for i in 0..lst.len().saturating_sub(1) {
        let current = *lst.get(i).ok_or_else(|| DecompError::index("sequence index"))?; // basic block

        if !ctx.s(current)?.is_monitor_enter {
          continue;
        }

        let next_direct = *lst.get(i + 1).ok_or_else(|| DecompError::index("sequence index"))?;
        let mut next = next_direct;
        let mut guard = 0usize;
        while ctx.s(next)?.type_ == StatementType::Sequence {
          next = ctx.first(next)?;
          guard += 1;
          if guard > ctx.arena.stats.len() + 1 {
            return Err(DecompError::illegal_state("cyclic statement tree"));
          }
        }

        if ctx.s(next)?.type_ != StatementType::CatchAll {
          continue;
        }
        let ca = next;
        let ca_first = ctx.first(ca)?;
        let (ca_handler, ca_is_finally) = {
          let d = ctx.s(ca)?.as_catch_all().ok_or_else(|| DecompError::class_cast("not a CatchAllStatement"))?;
          (d.handler.ok_or_else(|| DecompError::null("catch all without handler"))?, d.is_finally)
        };

        // See if the head of the synchronized is suitable.
        // In most cases, the synchronized block will contain a monitorexit in the exit block of the catchall.
        // If the synchronized statement ends in a throw expression, check for that too.
        let mut head_ok = ctx.contains_monitor_exit_or_athrow(ca_first)?;

        // In case the statement has no exit points, it will not have a monitorexit on the exit block because
        // there is no exit block. Consider it ok too.
        if !head_ok {
          head_ok = has_no_exits(ctx, ca_first)?;
        }

        // In the final case, we may have incorporated all the monitorexits into a finally block, which should be
        // semantically identical. Handle that too.
        if !head_ok {
          head_ok = ca_is_finally;
        }

        // If the body of the monitor ends in a throw, it won't have a monitor exit as the catch handler will call it.
        // We will also not have a monitorexit in an infinite loop as there is no way to leave the statement.
        // However, the handler *must* have a monitorexit!
        if head_ok && ctx.s(ca_handler)?.contains_monitor_exit {
          // remove monitorexit
          ctx.mark_monitorexit_dead(ca_first)?;
          ctx.mark_monitorexit_dead(ca_handler)?;

          // Sometimes trailing monitorexits occur in our or our parent's successor edges too, remove them too.
          for edge in ctx.get_successor_edge_view(ca, TYPE_REGULAR)?.to_vec() {
            let d = ctx.edge(edge)?.destination;
            ctx.mark_monitorexit_dead(d)?;
          }

          let ca_parent = ctx.s(ca)?.parent.ok_or_else(|| DecompError::null("catch all without parent"))?;
          for edge in ctx.get_successor_edge_view(ca_parent, TYPE_REGULAR)?.to_vec() {
            let d = ctx.edge(edge)?.destination;
            ctx.mark_monitorexit_dead(d)?;
          }

          // remove the head block from sequence
          let first_succ = *ctx
            .get_successor_edges(current, STATEDGE_DIRECT_ALL)?
            .first()
            .ok_or_else(|| DecompError::index("Index 0 out of bounds for length 0"))?;
          ctx.remove_successor(current, first_succ)?;

          for edge in ctx.get_predecessor_edges(current, STATEDGE_DIRECT_ALL)? {
            ctx.remove_predecessor(current, edge)?;
            ctx.change_edge_node(EdgeDirection::Forward, edge, next_direct)?;
            ctx.add_predecessor(next_direct, edge)?;
          }

          let cid = ctx.s(current)?.id;
          ctx.sm(stat)?.stats.remove_with_key(&cid);
          let new_first = ctx.s(stat)?.stats.first().copied();
          ctx.sm(stat)?.first = new_first;

          // new statement
          let sync = ctx.new_synchronized(current, ca_first, ca_handler)?;
          ctx.set_all_parent(sync)?;

          for edge in ctx.s(ca)?.label_edges.iter().copied().collect::<Vec<EdgeId>>() {
            ctx.add_labeled_edge(sync, edge)?;
          }

          ctx.add_new_successor(current, StatEdge::new(TYPE_REGULAR, current, ca_first))?;

          let ca_parent = ctx.s(ca)?.parent.ok_or_else(|| DecompError::null("catch all without parent"))?;
          ctx.replace_statement(ca_parent, ca, sync)?;
          found = true;
          res = true;
          break;
        }
      }

      if !found {
        break;
      }
    }
  }

  Ok(res)
}

/// Checks if a statement has no exits (disregarding exceptions) that lead outside the statement.
fn has_no_exits(ctx: &Ctx, head: StatId) -> Result<bool> {
  let mut stack: VecDeque<StatId> = VecDeque::new();
  stack.push_back(head);

  while let Some(stat) = stack.pop_front() {
    for suc in ctx.get_successor_edges(stat, STATEDGE_DIRECT_ALL)? {
      let dest = ctx.edge(suc)?.destination;
      if !ctx.contains_statement(head, dest)? {
        return Ok(false);
      }
    }
    stack.extend(ctx.stats_of(stat)?);
  }
  Ok(true)
}

fn is_placeholder(ctx: &Ctx, stat: StatId) -> Result<bool> {
  match &ctx.s(stat)?.kind {
    StatKind::General { placeholder } => Ok(*placeholder),
    _ => Err(DecompError::class_cast(format!("{} is not a GeneralStatement", ctx.s(stat)?))),
  }
}

fn process_statement(ctx: &mut Ctx, general: StatId, root: StatId, map_ext_post: &mut ExtPostMap) -> Result<bool> {
  let _g = depth::guard()?;

  if ctx.s(general)?.type_ == StatementType::Root {
    let stat = ctx.first(general)?;

    // Root statement consists of a singular basic block
    if ctx.s(stat)?.type_ == StatementType::BasicBlock {
      return Ok(true);
    }
    let complete = process_statement(ctx, stat, root, map_ext_post)?;
    if complete {
      // replace general purpose statement with simple one
      let sf = ctx.first(stat)?;
      ctx.replace_statement(general, stat, sf)?;
    }
    return Ok(complete);
  }

  // Map is empty or cleaned (only false in the case of an inherited postdominance set from a parent general statement recursion, i.e. subgraph)
  let mut map_refreshed = map_ext_post.is_empty();
  // the inherited map is only borrowed until it is replaced by a fresh one
  let mut own_map: Option<ExtPostMap> = None;

  for mapstage in 0..2 {
    let mut reducibility = 0;
    while reducibility < 5 {
      // FIXME: implement proper node splitting. For now up to 5 nodes in sequence are splitted.
      if reducibility > 0 {
        // take care of irreducible control flow graphs
        if irreducible_cfg_deobfuscator::is_statement_irreducible(ctx, general)? {
          if !irreducible_cfg_deobfuscator::split_irreducible_node(ctx, general)? {
            decompiler_context::log("Irreducible statement cannot be decomposed!", Severity::Error);
            note_decompose_failure("irreducible statement cannot be decomposed");
            break;
          }
          // Mirrors comment from reducibility loop, unsure if this is ever hit but it's here just in case
          if reducibility == 4 && (mapstage == 1 || map_refreshed) {
            decompiler_context::log("Irreducible statement too complex to be decomposed!", Severity::Error);
            ctx.root_add_comment(root, "$VF: Irreducible bytecode has more than 5 nodes in sequence and was not entirely decomposed", true)?;
          }
          ctx.root_add_comment(root, "$VF: Irreducible bytecode was duplicated to produce valid code", false)?;
        } else {
          // TODO: Originally this check was mapstage == 2, but that condition is never possible- why was it here?
          if mapstage == 1 || map_refreshed {
            // last chance lost
            decompiler_context::log("Statement cannot be decomposed although reducible!", Severity::Error);
            note_decompose_failure("statement cannot be decomposed although reducible");
          }
          break;
        }

        own_map = Some(IndexMap::default());
        map_refreshed = true;
      }

      // Try finding simple statements and subgraphs twice.
      // First time (i = 0), we try to use the conventional method of finding postdominators with strongly connected components and reverse post order
      // Second time (i = 1), we use a brute force method of simply using the reverse post order and relying on the extended post dominators
      for i in 0..2 {
        let forceall = i != 0;

        // Keep finding simple statements until subgraphs cannot be created.
        loop {
          let map: &mut ExtPostMap = match own_map.as_mut() {
            Some(m) => m,
            None => &mut *map_ext_post,
          };

          // Find statements in this subgraph from the basic blocks that comprise it
          if find_simple_statements(ctx, general, map)? {
            reducibility = 0;
          }

          // If every statement in this subgraph was discovered, return as we've decomposed this part of the graph
          if is_placeholder(ctx, general)? {
            return Ok(true);
          }

          // Find another subgraph to decompose within this subgraph, to simplify the current graph
          let stat = find_general_statement(ctx, general, forceall, map)?;

          match stat {
            Some(stat) => {
              // Recurse on the subgraph general statement that we found, and inherit the postdominator set if it's the first statement in the current general
              let complete = if ctx.s(general)?.first == Some(stat) {
                process_statement(ctx, stat, root, map)?
              } else {
                process_statement(ctx, stat, root, &mut IndexMap::default())?
              };

              if complete {
                // replace subgraph general purpose statement with simple one to complete this (outer) subgraph
                let sf = ctx.first(stat)?;
                ctx.replace_statement(general, stat, sf)?;
              } else {
                // Statement processing failed in an inner subgraph, so we give up here too
                return Ok(false);
              }

              // Replaced subgraph general statement with its contents, iterate simple statements again
              own_map = Some(IndexMap::default());
              map_refreshed = true;
              reducibility = 0;
            }
            None => break,
          }
        }
      }
      reducibility += 1;
    }

    if map_refreshed {
      // If the postdominators were refreshed, we know that the graph can't be decomposed and break out of the mapStage iteration, regardless of the stage
      break;
    }
    // Not refreshed (in the case of inherited postdominance set from parent subgraph) so we clean the map and try again
    own_map = Some(IndexMap::default());
  }

  Ok(false)
}

fn find_general_statement(ctx: &mut Ctx, stat: StatId, forceall: bool, map_ext_post: &mut ExtPostMap) -> Result<Option<StatId>> {
  if map_ext_post.is_empty() {
    let ext = fast_extended_postdominance_helper::get_extended_postdominators(ctx, stat)?;
    for (k, v) in ext {
      map_ext_post.insert(k, v);
    }
  }

  let vb_post: VBStyleCollection<Vec<i32>, i32> = if forceall {
    let mut vb_post: VBStyleCollection<Vec<i32>, i32> = VBStyleCollection::new();
    let lst_all = ctx.get_post_reverse_post_order_list(stat, None)?;

    for st in lst_all {
      let st_id = ctx.s(st)?.id;
      if let Some(set) = map_ext_post.get(&st_id) {
        let mut element = Vec::with_capacity(set.len());
        for integer in set {
          let s = ctx.s(stat)?.stats.get_with_key(integer).copied();
          let mut is_same = true;
          if let Some(s) = s {
            if ctx.has_successor(s, TYPE_FINALLYEXIT)? {
              is_same = does_finally_exit_match(ctx, st, s)?;
            }
          }

          if s.is_none() || is_same {
            element.push(*integer);
          }
        }
        vb_post.add_with_key(element, st_id); // FIXME: sort order!!
      }
    }

    // tail statements
    let first = ctx.first(stat)?;
    let first_id = ctx.s(first)?.id;
    if let Some(set_first) = map_ext_post.get(&first_id) {
      for &id in set_first {
        match vb_post.get_with_key_mut(&id) {
          Some(lst) => lst.push(id),
          None => vb_post.add_with_key(vec![id], id),
        }
      }
    }
    vb_post
  } else {
    calc_post_dominators(ctx, stat)?
  };

  let stats_len = ctx.s(stat)?.stats.len();

  for k in 0..vb_post.len() {
    let headid = *vb_post.get_key(k).ok_or_else(|| DecompError::null("postdominator key"))?;
    let posts = vb_post.get(k).map(Vec::as_slice).unwrap_or_default();

    if !map_ext_post.contains_key(&headid) && !(posts.len() == 1 && posts.first() == Some(&headid)) {
      continue;
    }

    // can be null for tail statements outside of this statement, their posts are null as well
    let head_opt = ctx.s(stat)?.stats.get_with_key(&headid).copied();

    for &post_id in posts {
      if post_id != headid {
        let set_ext_posts = map_ext_post.get(&headid).ok_or_else(|| DecompError::null("missing extended postdominators"))?;
        if !set_ext_posts.contains(&post_id) {
          continue;
        }
      }

      let post = match ctx.s(stat)?.stats.get_with_key(&post_id).copied() {
        Some(p) => p,
        None => continue, // possible in case of an inherited postdominance set
      };
      let head = head_opt.ok_or_else(|| DecompError::null(format!("statement {} not found", headid)))?;

      let same = post == head;

      let mut set_nodes: IndexSet<StatId> = IndexSet::default();
      let mut set_preds: HashSet<StatId> = HashSet::new();

      // collect statement nodes
      let mut set_handlers: IndexSet<StatId> = IndexSet::default();
      set_handlers.insert(head);
      loop {
        let mut handler_found = false;
        for handler in set_handlers.iter().copied().collect::<Vec<_>>() {
          if set_nodes.contains(&handler) {
            continue;
          }

          let mut add_handler = set_nodes.is_empty(); // first handler == head
          if !add_handler {
            let hdsupp = ctx.get_neighbours(handler, TYPE_EXCEPTION, EdgeDirection::Backward)?;
            add_handler = hdsupp.iter().all(|h| set_nodes.contains(h)) && (set_nodes.len() > hdsupp.len() || set_nodes.len() == 1);
            // strict subset
          }

          if add_handler {
            let mut lst_stack: VecDeque<StatId> = VecDeque::new();
            lst_stack.push_back(handler);

            while let Some(st) = lst_stack.pop_front() {
              if !(set_nodes.contains(&st) || (!same && st == post)) {
                set_nodes.insert(st);
                if st != head {
                  // record predeccessors except for the head
                  set_preds.extend(ctx.get_neighbours(st, TYPE_REGULAR, EdgeDirection::Backward)?);
                }

                // put successors on the stack
                lst_stack.extend(ctx.get_neighbours(st, TYPE_REGULAR, EdgeDirection::Forward)?);

                // exception edges
                set_handlers.extend(ctx.get_neighbours(st, TYPE_EXCEPTION, EdgeDirection::Forward)?);
              }
            }

            handler_found = true;
            set_handlers.shift_remove(&handler);
            break;
          }
        }

        if !handler_found {
          break;
        }
      }

      // check exception handlers
      set_handlers.clear();
      for st in &set_nodes {
        set_handlers.extend(ctx.get_neighbours(*st, TYPE_EXCEPTION, EdgeDirection::Forward)?);
      }
      set_handlers.retain(|h| !set_nodes.contains(h));

      // Make sure that all the nodes that we're trying to create a new subgraph from are found in any relevant exception handlers
      let mut exceptions_ok = true;
      for handler in &set_handlers {
        let exception_range = ctx.get_neighbours(*handler, TYPE_EXCEPTION, EdgeDirection::Backward)?;
        if !set_nodes.iter().all(|n| exception_range.contains(n)) {
          exceptions_ok = false;
          break;
        }
      }

      // build statement and return
      if exceptions_ok {
        set_preds.retain(|p| !set_nodes.contains(p));
        if set_preds.is_empty()
          && (set_nodes.len() > 1 || ctx.get_neighbours(head, TYPE_REGULAR, EdgeDirection::Backward)?.contains(&head))
          && set_nodes.len() < stats_len
          && check_synchronized_completeness(ctx, &set_nodes)?
        {
          let nodes: Vec<StatId> = set_nodes.iter().copied().collect();
          let res = ctx.new_general(head, &nodes, if same { None } else { Some(post) })?;
          ctx.collapse_nodes_to_statement(stat, res)?;
          return Ok(Some(res));
        }
      }
    }
  }

  Ok(None)
}

/// `st`: statement that we are checking postdominance for; `s`: statement that is being
/// considered for addition to st's postdominance set.
fn does_finally_exit_match(ctx: &Ctx, st: StatId, s: StatId) -> Result<bool> {
  for edge in ctx.get_successor_edge_view(s, TYPE_FINALLYEXIT)? {
    let finally_end = ctx.edge(*edge)?.source; // The last (postdominating) block in a finally construct

    // Find entrypoints to the dominating exit
    for pred in ctx.get_all_predecessor_edges(finally_end)? {
      // Does the current statement have a path to the finally end?
      if ctx.edge(pred)?.source == st {
        return Ok(true);
      }
    }
  }
  Ok(false)
}

fn check_synchronized_completeness(ctx: &Ctx, set_nodes: &IndexSet<StatId>) -> Result<bool> {
  // check exit nodes
  for stat in set_nodes {
    if ctx.s(*stat)?.is_monitor_enter {
      let lst_succs = ctx.get_successor_edges(*stat, STATEDGE_DIRECT_ALL)?;
      if lst_succs.len() != 1 {
        return Ok(false);
      }
      let e = ctx.edge(*lst_succs.first().ok_or_else(|| DecompError::index("successor"))?)?;
      if e.type_ != TYPE_REGULAR {
        return Ok(false);
      }
      if !set_nodes.contains(&e.destination) {
        return Ok(false);
      }
    }
  }
  Ok(true)
}

/// Try to collapse all nodes in the given general statement to a single node. When this
/// transformation is done, the general statement will be marked as placeholder.
fn find_simple_statements(ctx: &mut Ctx, stat: StatId, map_ext_post: &mut ExtPostMap) -> Result<bool> {
  let mut success = false;

  loop {
    let mut found = false;

    // Orders the statement in reverse post order with respect to post dominance, to ensure that the statement is built from the inside out
    let lst_stats = ctx.get_post_reverse_post_order_list(stat, None)?;
    for st in lst_stats {
      let result = match detect_statement(ctx, st)? {
        Some(r) => r,
        None => continue,
      };

      // If the statement we created contains the first statement of the general statement as it's first, we know that we've completed iteration
      let is_general = ctx.s(stat)?.type_ == StatementType::General;
      if is_general
        && !is_placeholder(ctx, stat)?
        && ctx.s(result)?.first == ctx.s(stat)?.first
        && ctx.s(stat)?.stats.len() == ctx.s(result)?.stats.len()
      {
        // mark general statement
        if let StatKind::General { placeholder } = &mut ctx.sm(stat)?.kind {
          *placeholder = true;
        }
      }

      ctx.collapse_nodes_to_statement(stat, result)?;

      // update the postdominator map
      if !map_ext_post.is_empty() {
        let mut set_old_nodes: HashSet<i32> = HashSet::new();
        for old in ctx.stats_of(result)? {
          set_old_nodes.insert(ctx.s(old)?.id);
        }

        let newid = ctx.s(result)?.id;

        for key in map_ext_post.keys().copied().collect::<Vec<_>>() {
          if set_old_nodes.contains(&key) {
            if let Some(mut set) = map_ext_post.shift_remove(&key) {
              set.retain(|x| !set_old_nodes.contains(x));
              map_ext_post.entry(newid).or_default().extend(set);
            }
          } else if let Some(set) = map_ext_post.get_mut(&key) {
            let oldsize = set.len();
            set.retain(|x| !set_old_nodes.contains(x));
            if set.len() < oldsize {
              set.insert(newid);
            }
          }
        }
      }

      found = true;
      break;
    }

    if found {
      success = true;
    } else {
      break;
    }
  }

  Ok(success)
}

fn detect_statement(ctx: &mut Ctx, head: StatId) -> Result<Option<StatId>> {
  if let Some(res) = ctx.do_is_head(head)? {
    return Ok(Some(res));
  }
  if let Some(res) = ctx.switch_is_head(head)? {
    return Ok(Some(res));
  }
  if let Some(res) = ctx.if_is_head(head)? {
    return Ok(Some(res));
  }
  // synchronized statements will be identified later
  // right now they are recognized as catchall
  if let Some(res) = ctx.sequence_is_head2_block(head)? {
    return Ok(Some(res));
  }
  if !ctx.has_successor(head, TYPE_EXCEPTION)? {
    return Ok(None);
  }
  if let Some(res) = ctx.catch_is_head(head)? {
    return Ok(Some(res));
  }
  if let Some(res) = ctx.catch_all_is_head(head)? {
    return Ok(Some(res));
  }
  Ok(None)
}
