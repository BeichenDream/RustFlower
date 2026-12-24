//! Port of `FinallyProcessor`: recognizes `finally` handlers and removes the inlined copies
//! of their code (or, if that is not possible, adds a semaphore variable).

use std::collections::VecDeque;
use foldhash::{HashMap, HashMapExt, HashSet, HashSetExt};
use std::sync::Arc;

use crate::util::{IndexMap, IndexSet};

use crate::code::bytecode_version::BytecodeVersion;
use crate::code::cfg::basic_block::{self as bb, BasicBlock};
use crate::code::cfg::control_flow_graph::ControlFlowGraph;
use crate::code::code_constants::*;
use crate::code::instruction::{Instruction, InstructionSequence};
use crate::error::{DecompError, Result, VecExt};
use crate::fernflower::decompiler_context;
use crate::fernflower::extern_::preferences as prefs;
use crate::ir::ctx::Ctx;
use crate::ir::{BlockId, ExprId, MdId, StatId, VarProcId};
use crate::modules::code::dead_code_helper;
use crate::modules::decompiler::expr_processor::ExprProcessor;
use crate::modules::decompiler::exps::constructors as cons;
use crate::modules::decompiler::exps::{ops, ExitType, ExprKind};
use crate::modules::decompiler::flow::direct_graph::DirectEdgeType;
use crate::modules::decompiler::flow::flatten_statements_helper::FlattenStatementsHelper;
use crate::modules::decompiler::sforms::sforms_constructor::SFormsConstructor;
use crate::modules::decompiler::sforms::simple_ssa_reassign;
use crate::modules::decompiler::stack_vars_processor;
use crate::modules::decompiler::stat_edge::TYPE_REGULAR;
use crate::modules::decompiler::stats::{StatKind, StatementType, STATEDGE_DIRECT_ALL};
use crate::modules::decompiler::vars::var_version_pair::VarVersionPair;
use crate::modules::decompiler::vars::var_versions_graph::VarVersionsGraph;
use crate::structs::gen::var_type::VARTYPE_INT;
use crate::structs::struct_class::{StructClass, StructMethod};

/// Information about a finally handler (`Record`).
struct Record {
  first_code: i32,
  exception_offset: i32,
  map_last: IndexMap<BlockId, bool>,
}

struct Area {
  start: BlockId,
  sample: IndexSet<BlockId>,
  /// True exit
  next: Option<BlockId>,
}

pub struct FinallyProcessor {
  finally_blocks: HashMap<BlockId, Option<i32>>,
  // seems to store catch-alls that can't be converted to a finally
  catchall_blocks: HashSet<BlockId>,
  method_descriptor: MdId,
  var_processor: VarProcId,
  ssuversions: Option<VarVersionsGraph>,
  /// rewritten variable index per instruction identity
  instr_rewrites: HashMap<u32, i32>,
}

fn block_of_statement(ctx: &Ctx, stat: StatId) -> Result<BlockId> {
  let bh = ctx.get_basichead(stat)?;
  ctx.s(bh)?.as_basic_block().map(|b| b.block).ok_or_else(|| DecompError::class_cast("basic head is not a basic block"))
}

fn catch_all_handler(ctx: &Ctx, fin: StatId) -> Result<StatId> {
  ctx.s(fin)?.as_catch_all().and_then(|d| d.handler).ok_or_else(|| DecompError::null("catch all without handler"))
}

impl FinallyProcessor {
  pub fn new(md: MdId, var_proc: VarProcId) -> Self {
    FinallyProcessor {
      finally_blocks: HashMap::new(),
      catchall_blocks: HashSet::new(),
      method_descriptor: md,
      var_processor: var_proc,
      ssuversions: None,
      instr_rewrites: HashMap::new(),
    }
  }

  /// `iterateGraph(cl, mt, root, graph)`
  pub fn iterate_graph(
    &mut self,
    ctx: &mut Ctx,
    cl: &Arc<StructClass>,
    mt: &Arc<StructMethod>,
    root: StatId,
    graph: &mut ControlFlowGraph,
  ) -> Result<bool> {
    self.ssuversions = None;
    let bytecode_version = mt.bytecode_version;

    let mut stack: Vec<StatId> = vec![root];

    while let Some(stat) = stack.pop() {
      if let Some(parent) = ctx.s(stat)?.parent {
        let ps = ctx.s(parent)?;
        if ps.type_ == StatementType::CatchAll && ps.first == Some(stat) && !ps.copied {
          let fin = parent;
          let head = block_of_statement(ctx, fin)?;
          let handler_stat = catch_all_handler(ctx, fin)?;
          let handler = block_of_statement(ctx, handler_stat)?;

          if self.catchall_blocks.contains(&handler) {
            // do nothing
          } else if let Some(var) = self.finally_blocks.get(&handler).copied() {
            let monitor = match var {
              Some(v) => Some(cons::new_var(ctx, v, Some(VARTYPE_INT), Some(self.var_processor), None)),
              None => None,
            };
            if let Some(d) = ctx.sm(fin)?.as_catch_all_mut() {
              d.is_finally = true;
              d.monitor = monitor;
            }
          } else {
            match self.get_finally_information(ctx, cl, mt, root, fin)? {
              None => {
                // inconsistent finally
                self.catchall_blocks.insert(handler);
                ctx.root_add_comment(root, "$VF: Could not inline inconsistent finally blocks", true)?;
              }
              Some(inf) => {
                if decompiler_context::get_option(prefs::FINALLY_DEINLINE) && self.verify_finally_ex(ctx, graph, fin, &inf)? {
                  inline_return_var(ctx, graph, handler, &inf)?;
                  self.finally_blocks.insert(handler, None);
                } else {
                  let var_index = ctx.next_var_index()?;
                  // Add the semaphore variable to the list so we can create a comment in the output
                  ctx.varproc_mut(self.var_processor)?.synthetic_semaphores.insert(var_index);
                  let fin_first = ctx.first(fin)?;
                  let set_try = get_all_basic_blocks(ctx, fin_first)?;
                  insert_semaphore(ctx, graph, &set_try, head, handler, var_index, &inf, bytecode_version)?;

                  self.finally_blocks.insert(handler, Some(var_index));

                  if decompiler_context::get_option(prefs::DECOMPILER_COMMENTS) {
                    ctx.root_add_comment(
                      root,
                      "$VF: Could not verify finally blocks. A semaphore variable has been added to preserve control flow.",
                      true,
                    )?;
                  }
                }

                dead_code_helper::remove_dead_blocks(&mut ctx.arena, graph)?; // e.g. multiple return blocks after a nested finally
                dead_code_helper::remove_empty_blocks(&mut ctx.arena, graph)?;
                dead_code_helper::merge_basic_blocks(&mut ctx.arena, graph)?;
              }
            }
            return Ok(true);
          }
        }
      }

      stack.extend(ctx.stats_of(stat)?);
    }

    Ok(false)
  }

  fn get_finally_information(
    &mut self,
    ctx: &mut Ctx,
    cl: &Arc<StructClass>,
    mt: &Arc<StructMethod>,
    root: StatId,
    fstat: StatId,
  ) -> Result<Option<Record>> {
    let proc = ExprProcessor::new(self.method_descriptor, self.var_processor);
    proc.process_statement(ctx, root, cl)?;

    if self.ssuversions.is_none() {
      // FIXME: don't split SSAU unless needed!
      let mut ssa = SFormsConstructor::new_ssa().without_read_counts();
      ssa.split_variables(ctx, root, mt)?;

      self.instr_rewrites = simple_ssa_reassign::reassign_ssa_form(ctx, &ssa, root)?;
      drop(ssa);

      stack_vars_processor::set_versions_to_null(ctx, root)?;

      let mut ssau = SFormsConstructor::new_ssau().without_read_counts();
      ssau.split_variables(ctx, root, mt)?;

      // (the version graph is kept, the constructor dropped)
      let kind = std::mem::replace(
        &mut ssau.kind,
        crate::modules::decompiler::sforms::sforms_constructor::SFormsKind::Ssa(Default::default()),
      );
      self.ssuversions = match kind {
        crate::modules::decompiler::sforms::sforms_constructor::SFormsKind::Ssau(d) => Some(d.ssu_versions),
        _ => None,
      };
      stack_vars_processor::set_versions_to_null(ctx, root)?;
    }

    let mut map_last: IndexMap<BlockId, bool> = IndexMap::default();

    let handler = catch_all_handler(ctx, fstat)?;
    let first_block_statement = ctx.get_basichead(handler)?;
    let first_basic_block = block_of_statement(ctx, first_block_statement)?;

    let instr_first = match ctx.block(first_basic_block)?.seq.instructions().first() {
      None => return Ok(None),
      Some(i) => i.clone(),
    };

    let mut firstcode = match instr_first.opcode {
      OPC_POP => 1,
      OPC_ASTORE => 2,
      _ => 0,
    };

    let mut ssa = SFormsConstructor::new_ssa().without_read_counts();
    ssa.split_variables(ctx, root, mt)?;

    let lst_exprents = ctx.s(first_block_statement)?.exprents.clone().unwrap_or_default();
    let assign = *lst_exprents
      .get(if firstcode == 2 { 1 } else { 0 })
      .ok_or_else(|| DecompError::index("finally handler without expressions"))?;
    let left = ctx.e(assign)?.as_assignment().map(|a| a.left).ok_or_else(|| DecompError::class_cast("not an AssignmentExprent"))?;
    let varpaar = ctx.e(left)?.as_var().map(|v| v.var_version_pair()).ok_or_else(|| DecompError::class_cast("not a VarExprent"))?;

    let dgraph = FlattenStatementsHelper::build(ctx, root)?;

    let mut stack: VecDeque<_> = VecDeque::new();
    stack.push_back(dgraph.first()?);
    let mut set_visited = HashSet::new();

    let var_pair_of = |ctx: &Ctx, e: ExprId| -> Result<Option<VarVersionPair>> { Ok(ctx.e(e)?.as_var().map(|v| v.var_version_pair())) };

    while let Some(node) = stack.pop_front() {
      if !set_visited.insert(node) {
        continue;
      }

      let n = dgraph.node(node)?;
      let block_statement = match n.block {
        Some(b) => Some(b),
        None => {
          let preds = n.predecessors(DirectEdgeType::Regular);
          if preds.len() == 1 {
            match preds.first() {
              Some(p) => dgraph.node(p.source)?.block,
              None => None,
            }
          } else {
            None
          }
        }
      };

      let mut is_true_exit = true;

      if firstcode != 1 {
        is_true_exit = false;

        // Try to find the "true path" of the finally block by searching for a relevant 'athrow <var>'.
        let start_idx = if Some(first_block_statement) == n.block { if firstcode == 2 { 2 } else { 1 } } else { 0 };

        let exprents = dgraph.exprents(ctx, node)?;
        for i in start_idx..exprents.len() {
          let exprent = *exprents.get(i).ok_or_else(|| DecompError::index("exprent index"))?;

          if firstcode == 0 {
            let mut lst = ops::get_all_exprents(ctx, exprent)?;
            lst.push(exprent);

            let mut found = false;
            for expr in lst {
              if var_pair_of(ctx, expr)? == Some(varpaar) {
                found = true;
                break;
              }
            }

            if found {
              let ok = match &ctx.e(exprent)?.kind {
                ExprKind::Exit(ex) => {
                  ex.exit_type == ExitType::Throw
                    && match ex.value {
                      Some(v) => ctx.e(v)?.is_var(),
                      None => false,
                    }
                }
                _ => false,
              };
              if !ok {
                return Ok(None);
              }
              is_true_exit = true;
            }
          } else if firstcode == 2 {
            // search for a load instruction
            let (aleft, aright) = match ctx.e(exprent)?.as_assignment() {
              Some(a) => (a.left, a.right),
              None => continue,
            };
            if var_pair_of(ctx, aright)? == Some(varpaar) {
              let next: Option<ExprId> = if i == exprents.len() - 1 {
                let succs = n.successors(DirectEdgeType::Regular);
                if succs.len() == 1 {
                  match succs.first() {
                    Some(s) => dgraph.exprents(ctx, s.destination)?.first().copied(),
                    None => None,
                  }
                } else {
                  None
                }
              } else {
                exprents.get(i + 1).copied()
              };

              let mut found = false;
              if let Some(next) = next {
                let exit_value = match &ctx.e(next)?.kind {
                  ExprKind::Exit(ex) if ex.exit_type == ExitType::Throw => ex.value,
                  _ => None,
                };
                if let Some(v) = exit_value {
                  if ctx.e(v)?.is_var() && ops::equals(ctx, aleft, v)? {
                    found = true;
                  }
                }
              }

              if !found {
                return Ok(None);
              }
              is_true_exit = true;
            }
          }
        }
      }

      // find finally exits
      if let Some(bs) = block_statement {
        if let Some(bsblock) = ctx.s(bs)?.as_basic_block().map(|b| b.block) {
          for edge in ctx.get_successor_edges(bs, STATEDGE_DIRECT_ALL)? {
            let (etype, dest) = {
              let e = ctx.edge(edge)?;
              (e.type_, e.destination)
            };
            if etype != TYPE_REGULAR && ctx.contains_statement(handler, bs)? && !ctx.contains_statement(handler, dest)? {
              let existing_flag = map_last.get(&bsblock).copied();
              // note: the dummy node is also processed!
              if existing_flag != Some(true) {
                map_last.insert(bsblock, is_true_exit);
                break;
              }
            }
          }
        }
      }

      for suc in dgraph.node(node)?.successors(DirectEdgeType::Regular) {
        stack.push_back(suc.destination);
      }
    }

    // empty finally block?
    if ctx.s(handler)?.type_ == StatementType::BasicBlock {
      let is_first_last = map_last.contains_key(&first_basic_block);
      let len = ctx.block(first_basic_block)?.seq.length();

      let is_empty = match firstcode {
        0 => is_first_last && len == 1,
        1 => len == 1,
        2 => {
          if is_first_last {
            len == 3
          } else {
            len == 1
          }
        }
        _ => false,
      };

      if is_empty {
        firstcode = 3;
      }
    }

    Ok(Some(Record { first_code: firstcode, exception_offset: instr_first.start_offset, map_last }))
  }

  fn verify_finally_ex(&mut self, ctx: &mut Ctx, graph: &mut ControlFlowGraph, fstat: StatId, information: &Record) -> Result<bool> {
    let fin_first = ctx.first(fstat)?;
    let handler = catch_all_handler(ctx, fstat)?;
    let try_blocks = get_all_basic_blocks(ctx, fin_first)?;
    let catch_blocks = get_all_basic_blocks(ctx, handler)?;

    let finallytype = information.first_code;
    let map_last = &information.map_last;

    let mut first = block_of_statement(ctx, handler)?;
    let mut skipped_first = false;

    if finallytype == 3 {
      // empty finally
      remove_exception_instructions_ex(ctx, first, 3, finallytype)?;

      if map_last.contains_key(&first) {
        graph.finally_exits.insert(first);
      }
      return Ok(true);
    } else if ctx.block(first)?.seq.length() == 1 && finallytype > 0 {
      let firstsuc = *ctx.block(first)?.succs.first().ok_or_else(|| DecompError::index("Index 0 out of bounds for length 0"))?;
      if catch_blocks.contains(&firstsuc) {
        first = firstsuc;
        skipped_first = true;
      }
    }

    // identify start blocks
    let mut start_blocks: IndexSet<BlockId> = IndexSet::default();
    for block in &try_blocks {
      start_blocks.extend(ctx.block(*block)?.succs.iter().copied());
    }
    // throw in the try body will point directly to the dummy exit
    // so remove dummy exit
    start_blocks.shift_remove(&graph.last);
    start_blocks.retain(|b| !try_blocks.contains(b));

    let mut lst_areas: Vec<Area> = Vec::new();
    for start in start_blocks {
      let arr = match self.compare_subgraphs_ex(ctx, graph, start, &catch_blocks, first, finallytype, map_last, skipped_first)? {
        None => return Ok(false),
        Some(a) => a,
      };
      lst_areas.push(arr);
    }

    // delete areas
    for area in &lst_areas {
      delete_area(ctx, graph, area)?;
    }

    // INFO: empty basic blocks may remain in the graph!
    for (last, is_true) in map_last {
      if *is_true {
        remove_exception_instructions_ex(ctx, *last, 2, finallytype)?;
        graph.finally_exits.insert(*last);
      }
    }

    let hb = block_of_statement(ctx, handler)?;
    remove_exception_instructions_ex(ctx, hb, 1, finallytype)?;

    Ok(true)
  }

  #[allow(clippy::too_many_arguments)]
  fn compare_subgraphs_ex(
    &mut self,
    ctx: &mut Ctx,
    graph: &mut ControlFlowGraph,
    start_sample: BlockId,
    catch_blocks: &IndexSet<BlockId>,
    start_catch: BlockId,
    finallytype: i32,
    map_last: &IndexMap<BlockId, bool>,
    skipped_first: bool,
  ) -> Result<Option<Area>> {
    struct BlockStackEntry {
      block_catch: BlockId,
      block_sample: BlockId,
      // TODO: correct handling (merging) of multiple paths
      lst_store_vars: Vec<[i32; 2]>,
    }

    let mut stack: VecDeque<BlockStackEntry> = VecDeque::new();
    let mut set_sample: IndexSet<BlockId> = IndexSet::default();
    let mut map_next: IndexMap<String, [Option<BlockId>; 3]> = IndexMap::default();

    stack.push_back(BlockStackEntry { block_catch: start_catch, block_sample: start_sample, lst_store_vars: Vec::new() });

    while let Some(entry) = stack.pop_front() {
      let block_catch = entry.block_catch;
      let block_sample = entry.block_sample;
      let mut lst_store_vars = entry.lst_store_vars.clone();

      let is_first_block = !skipped_first && block_catch == start_catch;
      let is_last_block = map_last.contains_key(&block_catch);
      let is_true_last_block = is_last_block && map_last.get(&block_catch).copied().unwrap_or(false);

      let t = (if is_first_block { 1 } else { 0 }) | (if is_true_last_block { 2 } else { 0 });
      if !self.compare_basic_blocks_ex(ctx, graph, block_catch, block_sample, t, finallytype, &mut lst_store_vars)? {
        return Ok(None);
      }

      let catch_succs = ctx.block(block_catch)?.succs.clone();
      let sample_succs = ctx.block(block_sample)?.succs.clone();
      if sample_succs.len() != catch_succs.len() {
        return Ok(None);
      }

      set_sample.insert(block_sample);

      // direct successors
      for (suc_catch, suc_sample) in catch_succs.iter().zip(sample_succs.iter()) {
        if catch_blocks.contains(suc_catch) && !set_sample.contains(suc_sample) {
          stack.push_back(BlockStackEntry { block_catch: *suc_catch, block_sample: *suc_sample, lst_store_vars: lst_store_vars.clone() });
        }
      }

      // exception successors
      if is_last_block && ctx.block(block_sample)?.seq.is_empty() {
        // do nothing, blockSample will be removed anyway
      } else {
        let catch_exc = ctx.block(block_catch)?.succ_exceptions.clone();
        let sample_exc = ctx.block(block_sample)?.succ_exceptions.clone();
        if catch_exc.len() == sample_exc.len() {
          for (suc_catch, suc_sample) in catch_exc.iter().zip(sample_exc.iter()) {
            let exc_catch = graph
              .get_exception_range(*suc_catch, block_catch)
              .ok_or_else(|| DecompError::null("exception range not found"))?
              .get_unique_exceptions_string();
            let exc_sample = graph
              .get_exception_range(*suc_sample, block_sample)
              .ok_or_else(|| DecompError::null("exception range not found"))?
              .get_unique_exceptions_string();

            // FIXME: compare handlers if possible
            if exc_catch == exc_sample {
              if catch_blocks.contains(suc_catch) && !set_sample.contains(suc_sample) {
                let mut lst = lst_store_vars.clone();

                let ic = ctx.block(*suc_catch)?.seq.instructions().first().cloned();
                let is = ctx.block(*suc_sample)?.seq.instructions().first().cloned();
                if let (Some(instr_catch), Some(instr_sample)) = (ic, is) {
                  if instr_catch.opcode == OPC_ASTORE && instr_sample.opcode == OPC_ASTORE {
                    lst.push([instr_catch.operand(0)?, instr_sample.operand(0)?]);
                  }
                }

                stack.push_back(BlockStackEntry { block_catch: *suc_catch, block_sample: *suc_sample, lst_store_vars: lst });
              }
            } else {
              return Ok(None);
            }
          }
        } else {
          return Ok(None);
        }
      }

      if is_last_block {
        let mut set_succs: IndexSet<BlockId> = ctx.block(block_sample)?.succs.iter().copied().collect();
        set_succs.retain(|s| !set_sample.contains(s));
        for stackent in &stack {
          set_succs.shift_remove(&stackent.block_sample);
        }

        for succ in set_succs {
          if graph.last != succ {
            // FIXME: why?
            let key = format!("{}#{}", ctx.block(block_sample)?.id, ctx.block(succ)?.id);
            map_next.insert(key, [Some(block_sample), Some(succ), if is_true_last_block { Some(succ) } else { None }]);
          }
        }
      }
    }

    let set_next: Vec<[Option<BlockId>; 3]> = map_next.values().copied().collect();
    let next = get_unique_next(ctx, graph, &set_next)?;
    // (the side exits are only compared when validating the decompiled code)
    Ok(Some(Area { start: start_sample, sample: set_sample, next }))
  }

  #[allow(clippy::too_many_arguments)]
  fn compare_basic_blocks_ex(
    &mut self,
    ctx: &mut Ctx,
    graph: &mut ControlFlowGraph,
    pattern: BlockId,
    sample: BlockId,
    type_: i32,
    finallytype: i32,
    lst_store_vars: &mut Vec<[i32; 2]>,
  ) -> Result<bool> {
    let mut seq_pattern: Vec<Instruction> = ctx.block(pattern)?.seq.instructions().to_vec();

    if type_ != 0 {
      if (type_ & 1) > 0 && finallytype > 0 {
        // first
        if !seq_pattern.is_empty() {
          seq_pattern.remove(0);
        } else {
          return Err(DecompError::index("instruction index 0 out of bounds"));
        }
      }

      if (type_ & 2) > 0 {
        // last
        if finallytype == 0 || finallytype == 2 {
          seq_pattern.pop();
        }
        if finallytype == 2 {
          seq_pattern.pop();
        }
      }
    }

    let sample_len = ctx.block(sample)?.seq.length();
    if seq_pattern.len() > sample_len {
      return Ok(false);
    }

    for (i, instr_pattern) in seq_pattern.iter().enumerate() {
      let instr_sample = ctx.block(sample)?.seq.get_instr(i)?.clone();
      // compare instructions with respect to jumps
      if !self.equal_instructions(instr_pattern, &instr_sample, lst_store_vars)? {
        return Ok(false);
      }
    }

    if seq_pattern.len() < sample_len {
      // split in two blocks
      let mut seq = InstructionSequence::new();
      let mut old_offsets: VecDeque<i32> = VecDeque::new();
      let mut i = sample_len;
      while i > seq_pattern.len() {
        i -= 1;
        let b = ctx.block_mut(sample)?;
        let instr = b.seq.get_instr(i)?.clone();
        seq.insert_instruction(0, instr)?;
        old_offsets.push_front(b.get_old_offset(i));
        b.seq.remove_instruction(i)?;
        if i < b.instr_old_offsets.len() {
          b.instr_old_offsets.remove(i);
        }
      }

      graph.last_id += 1;
      let mut nb = BasicBlock::new(graph.last_id);
      nb.seq = seq;
      nb.instr_old_offsets.extend(old_offsets);
      let newblock = ctx.arena.add_block(nb);

      // move successors
      let lst_temp = ctx.block(sample)?.succs.clone();
      for suc in lst_temp {
        bb::remove_successor(&mut ctx.arena, sample, suc)?;
        bb::add_successor(&mut ctx.arena, newblock, suc)?;
      }

      bb::add_successor(&mut ctx.arena, sample, newblock)?;

      let nid = ctx.block(newblock)?.id;
      graph.blocks.add_with_key(newblock, nid);

      if graph.finally_exits.contains(&sample) {
        graph.finally_exits.shift_remove(&sample);
        graph.finally_exits.insert(newblock);
      }

      // copy exception edges and extend protected ranges
      let succ_exc = ctx.block(sample)?.succ_exceptions.clone();
      for hd in succ_exc {
        bb::add_successor_exception(&mut ctx.arena, newblock, hd)?;
        let range = graph.get_exception_range_mut(hd, sample).ok_or_else(|| DecompError::null("exception range not found"))?;
        range.protected_range.push(newblock);
      }
    }

    Ok(true)
  }

  /// `equalInstructions(first, second, lstStoreVars)`
  pub fn equal_instructions(&self, first: &Instruction, second: &Instruction, lst_store_vars: &mut Vec<[i32; 2]>) -> Result<bool> {
    if !Instruction::similar(first, second) {
      return Ok(false);
    }

    if first.group != GROUP_JUMP && first.group != GROUP_SWITCH {
      // FIXME: switch comparison
      for i in 0..first.operands_count() {
        let mut first_op = first.operand(i)?;
        let mut second_op = second.operand(i)?;
        if first_op != second_op {
          // a-load/store instructions
          if first.opcode == OPC_ALOAD {
            for arr in lst_store_vars.iter() {
              if arr[0] == first_op && arr[1] == second_op {
                return Ok(true);
              }
            }
          } else if first.opcode == OPC_ASTORE {
            lst_store_vars.push([first_op, second_op]);
            return Ok(true);
          }

          let mut ok = false;
          if is_opc_var(first.opcode) {
            // Find rewritten variables
            if let Some(v) = self.instr_rewrites.get(&first.uid) {
              first_op = *v;
            }
            if let Some(v) = self.instr_rewrites.get(&second.uid) {
              second_op = *v;
            }

            let ssu = self.ssuversions.as_ref().ok_or_else(|| DecompError::null("ssu versions not computed"))?;
            if ssu.are_vars_analogous(first_op, second_op)? {
              ok = true;
            }
            // TODO: validate direct assignments
          }

          if !ok {
            return Ok(false);
          }
        }
      }
    }
    Ok(true)
  }
}

fn is_opc_var(opc: i32) -> bool {
  (OPC_ILOAD..=OPC_SASTORE).contains(&opc) || opc == OPC_IINC
}

fn get_unique_next(ctx: &mut Ctx, graph: &mut ControlFlowGraph, set_next: &[[Option<BlockId>; 3]]) -> Result<Option<BlockId>> {
  // precondition: there is at most one true exit path in a finally statement
  let mut next: Option<BlockId> = None;
  let mut multiple = false;

  for arr in set_next {
    if arr[2].is_some() {
      next = arr[1];
      multiple = false;
      break;
    }
    if next.is_none() {
      next = arr[1];
    } else if next != arr[1] {
      multiple = true;
    }
    if let Some(a1) = arr[1] {
      if ctx.block(a1)?.preds.len() == 1 {
        next = arr[1];
      }
    }
  }

  if multiple {
    // TODO: generic solution
    let nb = next.ok_or_else(|| DecompError::null("no next block"))?;
    for arr in set_next {
      let block = arr[1].ok_or_else(|| DecompError::null("no next block"))?;
      if block != nb {
        let next_succs = ctx.block(nb)?.succs.clone();
        let block_succs = ctx.block(block)?.succs.clone();
        let equal_sets = next_succs.len() == block_succs.len() && {
          let set: HashSet<BlockId> = next_succs.iter().copied().collect();
          let other: HashSet<BlockId> = block_succs.iter().copied().collect();
          set.is_subset(&other)
        };
        if !equal_sets {
          return Ok(None);
        }
        let seq_next = ctx.block(nb)?.seq.instructions().to_vec();
        let seq_block = ctx.block(block)?.seq.instructions().to_vec();
        if seq_next.len() != seq_block.len() {
          return Ok(None);
        }
        for (instr_next, instr_block) in seq_next.iter().zip(seq_block.iter()) {
          if !Instruction::similar(instr_next, instr_block) {
            return Ok(None);
          }
          for j in 0..instr_next.operands_count() {
            if instr_next.operand(j)? != instr_block.operand(j)? {
              return Ok(None);
            }
          }
        }
      }
    }

    for arr in set_next {
      if arr[1] != next {
        if let (Some(a0), Some(a1)) = (arr[0], arr[1]) {
          // FIXME: exception edge possible?
          bb::remove_successor(&mut ctx.arena, a0, a1)?;
          bb::add_successor(&mut ctx.arena, a0, nb)?;
        }
      }
    }

    dead_code_helper::remove_dead_blocks(&mut ctx.arena, graph)?;
  }

  Ok(next)
}

fn delete_area(ctx: &mut Ctx, graph: &mut ControlFlowGraph, area: &Area) -> Result<()> {
  let start = area.start;
  let next = match area.next {
    Some(n) => n,
    // dummy exit block
    None => graph.last,
  };

  if Some(start) == area.next {
    return Ok(());
  }

  // collect common exception ranges of predecessors and successors
  let mut set_common_exception_handlers: IndexSet<BlockId> = ctx.block(next)?.succ_exceptions.iter().copied().collect();
  for pred in ctx.block(start)?.preds.clone() {
    let pe: HashSet<BlockId> = ctx.block(pred)?.succ_exceptions.iter().copied().collect();
    set_common_exception_handlers.retain(|h| pe.contains(h));
  }

  let mut is_outside_range = false;

  let set_predecessors: IndexSet<BlockId> = ctx.block(start)?.preds.iter().copied().collect();

  // replace start with next
  for pred in &set_predecessors {
    bb::replace_successor(&mut ctx.arena, *pred, start, next)?;
  }

  let set_blocks = &area.sample;

  // range identity -> handler (ranges may be dropped from the graph while blocks are removed)
  let mut set_common_removed_exception_ranges: Option<IndexMap<u32, BlockId>> = None;

  // remove all the blocks inbetween
  for block in set_blocks {
    // artificial basic blocks (those resulted from splitting)
    // can belong to more than one area
    let bid = ctx.block(*block)?.id;
    if !graph.blocks.contains_key(&bid) {
      continue;
    }

    let succ_exc = ctx.block(*block)?.succ_exceptions.clone();
    if !set_common_exception_handlers.iter().all(|h| succ_exc.contains(h)) {
      is_outside_range = true;
    }

    let mut set_removed_exception_ranges: IndexMap<u32, BlockId> = IndexMap::default();
    for handler in &succ_exc {
      let range = graph.get_exception_range(*handler, *block).ok_or_else(|| DecompError::null("exception range not found"))?;
      set_removed_exception_ranges.insert(range.uid, range.handler);
    }

    match &mut set_common_removed_exception_ranges {
      None => set_common_removed_exception_ranges = Some(set_removed_exception_ranges),
      Some(common) => common.retain(|r, _| set_removed_exception_ranges.contains_key(r)),
    }

    // shift extern edges on splitted blocks
    let (empty, succs) = {
      let b = ctx.block(*block)?;
      (b.seq.is_empty(), b.succs.clone())
    };
    if empty && succs.len() == 1 {
      let succ = *succs.first().ok_or_else(|| DecompError::index("successor"))?;
      for pred in ctx.block(*block)?.preds.clone() {
        if !set_blocks.contains(&pred) {
          bb::replace_successor(&mut ctx.arena, pred, *block, succ)?;
        }
      }

      if graph.first == *block {
        graph.first = succ;
      }
    }

    graph.remove_block(&mut ctx.arena, *block)?;
  }

  if is_outside_range {
    // new empty block
    graph.last_id += 1;
    let emptyblock = ctx.arena.add_block(BasicBlock::new(graph.last_id));
    let eid = ctx.block(emptyblock)?.id;
    graph.blocks.add_with_key(emptyblock, eid);

    // add to ranges if necessary (ranges dropped from the graph only get the edge)
    if let Some(ranges) = &set_common_removed_exception_ranges {
      for (uid, handler) in ranges {
        bb::add_successor_exception(&mut ctx.arena, emptyblock, *handler)?;
        if let Some(r) = graph.exceptions.iter_mut().find(|r| r.uid == *uid) {
          r.protected_range.push(emptyblock);
        }
      }
    }

    // insert between predecessors and next
    bb::add_successor(&mut ctx.arena, emptyblock, next)?;
    for pred in &set_predecessors {
      bb::replace_successor(&mut ctx.arena, *pred, next, emptyblock)?;
    }
  }
  Ok(())
}

fn remove_exception_instructions_ex(ctx: &mut Ctx, block: BlockId, blocktype: i32, finallytype: i32) -> Result<()> {
  let b = ctx.block_mut(block)?;

  if finallytype == 3 {
    // empty finally handler
    let mut i = b.seq.length();
    while i > 0 {
      i -= 1;
      b.seq.remove_instruction(i)?;
      b.instr_old_offsets.remove_checked(i)?;
    }
  } else {
    if (blocktype & 1) > 0 && (finallytype == 2 || finallytype == 1) {
      // first; astore or pop
      b.seq.remove_instruction(0)?;
      b.instr_old_offsets.remove_checked(0)?;
    }

    if (blocktype & 2) > 0 {
      // last
      if finallytype == 2 || finallytype == 0 {
        b.seq.remove_last();
        // `instrOldOffsets.remove(instrOldOffsets.size() - 1)`
        if b.instr_old_offsets.pop().is_none() {
          return Err(DecompError::list_index(-1, 0));
        }
      }

      if finallytype == 2 {
        // astore
        b.seq.remove_last();
        if b.instr_old_offsets.pop().is_none() {
          return Err(DecompError::list_index(-1, 0));
        }
      }
    }
  }
  Ok(())
}

const STORE_CODES: [i32; 5] = [OPC_ISTORE, OPC_LSTORE, OPC_FSTORE, OPC_DSTORE, OPC_ASTORE];
const NEXT_CODES: [[i32; 2]; 5] =
  [[OPC_ILOAD, OPC_IRETURN], [OPC_LLOAD, OPC_LRETURN], [OPC_FLOAD, OPC_FRETURN], [OPC_DLOAD, OPC_DRETURN], [OPC_ALOAD, OPC_ARETURN]];

/// Try to inline `istore <v>; (successor) iload <v>; ireturn` into the predecessor.
fn inline_return_var(ctx: &mut Ctx, graph: &mut ControlFlowGraph, handler: BlockId, inf: &Record) -> Result<()> {
  // Find all exception ranges with this finally block as the handler
  let ranges: Vec<Vec<BlockId>> = graph.exceptions.iter().filter(|e| e.handler == handler).map(|e| e.protected_range.clone()).collect();

  let mut exits: IndexSet<BlockId> = IndexSet::default();
  for range in &ranges {
    // For each range, find the exit blocks
    for block in range {
      let block_ex = ctx.block(*block)?.succ_exceptions.clone();
      for suc in ctx.block(*block)?.succs.clone() {
        // Leaving the exception handler
        if ctx.block(suc)?.succ_exceptions != block_ex {
          exits.insert(*block);
        }
      }
    }
  }

  for exit in exits {
    // We only want exits with 1 successor block
    let (succs, last_instr) = {
      let b = ctx.block(exit)?;
      (b.succs.clone(), b.seq.last().cloned())
    };
    let instr = match last_instr {
      Some(i) if succs.len() == 1 => i,
      _ => continue,
    };

    let index = match STORE_CODES.iter().position(|c| *c == instr.opcode) {
      Some(i) => i,
      None => continue,
    };

    let succ = *succs.first().ok_or_else(|| DecompError::index("successor"))?;
    {
      let s = ctx.block(succ)?;
      if s.preds.len() != 1 || !s.pred_exceptions.is_empty() {
        continue;
      }
    }

    let next_seq = ctx.block(succ)?.seq.instructions().to_vec();
    // Returns in finally blocks are always placed before the exception block
    if next_seq.len() == 2 {
      let (n0, n1) = match (next_seq.first(), next_seq.get(1)) {
        (Some(a), Some(b)) => (a.clone(), b.clone()),
        _ => continue,
      };
      let codes = NEXT_CODES.get(index).ok_or_else(|| DecompError::index("store code"))?;
      // Check if next block's sequence is load and return; make sure variable index is correct
      if n0.start_offset < inf.exception_offset && n0.opcode == codes[0] && n1.opcode == codes[1] && instr.operand(0)? == n0.operand(0)? {
        // remove store, add return
        let eb = ctx.block_mut(exit)?;
        eb.seq.remove_last();
        eb.seq.add_instruction(n1);

        // Clear next exception range, mergeBasicBlocks will take care of it
        ctx.block_mut(succ)?.seq.clear();
      }
    }
  }
  Ok(())
}

#[allow(clippy::too_many_arguments)]
fn insert_semaphore(
  ctx: &mut Ctx,
  graph: &mut ControlFlowGraph,
  set_try: &IndexSet<BlockId>,
  head: BlockId,
  handler: BlockId,
  var: i32,
  information: &Record,
  bytecode_version: BytecodeVersion,
) -> Result<()> {
  let mut set_copy: IndexSet<BlockId> = set_try.clone();

  let finallytype = information.first_code;
  let map_last = &information.map_last;

  // first and last statements
  remove_exception_instructions_ex(ctx, handler, 1, finallytype)?;
  for (last, is_true) in map_last {
    if *is_true {
      remove_exception_instructions_ex(ctx, *last, 2, finallytype)?;
      graph.finally_exits.insert(*last);
    }
  }

  let store_length = if var <= 3 {
    1
  } else if var <= 128 {
    2
  } else {
    4
  };

  let semaphore_seq = |value: i32| -> InstructionSequence {
    let mut seq = InstructionSequence::new();
    seq.add_instruction(Instruction::create(OPC_BIPUSH, false, GROUP_GENERAL, bytecode_version, smallvec::smallvec![value], -1, 1));
    seq.add_instruction(Instruction::create(OPC_ISTORE, false, GROUP_GENERAL, bytecode_version, smallvec::smallvec![var], -1, store_length));
    seq
  };

  // disable semaphore at statement exit points
  for block in set_try {
    let lst_succ = ctx.block(*block)?.succs.clone();
    for dest in lst_succ {
      // break out
      if dest != graph.last && !set_copy.contains(&dest) {
        // build a separate block
        graph.last_id += 1;
        let mut nb = BasicBlock::new(graph.last_id);
        nb.seq = semaphore_seq(0);
        let newblock = ctx.arena.add_block(nb);

        // insert between block and dest
        bb::replace_successor(&mut ctx.arena, *block, dest, newblock)?;
        bb::add_successor(&mut ctx.arena, newblock, dest)?;
        set_copy.insert(newblock);
        let nid = ctx.block(newblock)?.id;
        graph.blocks.add_with_key(newblock, nid);

        // exception ranges
        // FIXME: special case synchronized

        // copy exception edges and extend protected ranges
        for hd in ctx.block(*block)?.succ_exceptions.clone() {
          bb::add_successor_exception(&mut ctx.arena, newblock, hd)?;
          let range = graph.get_exception_range_mut(hd, *block).ok_or_else(|| DecompError::null("exception range not found"))?;
          range.protected_range.push(newblock);
        }
      }
    }
  }

  // enable semaphore at the statement entrance
  graph.last_id += 1;
  let mut nh = BasicBlock::new(graph.last_id);
  nh.seq = semaphore_seq(1);
  let newhead = ctx.arena.add_block(nh);

  insert_block_before(ctx, graph, head, newhead)?;

  // initialize semaphor with false
  graph.last_id += 1;
  let mut nhi = BasicBlock::new(graph.last_id);
  nhi.seq = semaphore_seq(0);
  let newheadinit = ctx.arena.add_block(nhi);

  insert_block_before(ctx, graph, newhead, newheadinit)?;

  set_copy.insert(newhead);
  set_copy.insert(newheadinit);

  let handlers: IndexSet<BlockId> = ctx.block(newheadinit)?.succ_exceptions.iter().copied().collect();
  for hd in handlers {
    let range = match graph.get_exception_range_mut(hd, newheadinit) {
      Some(r) => r,
      None => return Err(DecompError::null("exception range not found")),
    };
    if range.protected_range.iter().all(|b| set_copy.contains(b)) {
      if let Some(p) = range.protected_range.iter().position(|b| *b == newheadinit) {
        range.protected_range.remove(p);
      }
      bb::remove_successor_exception(&mut ctx.arena, newheadinit, hd)?;
    }
  }
  Ok(())
}

fn insert_block_before(ctx: &mut Ctx, graph: &mut ControlFlowGraph, oldblock: BlockId, newblock: BlockId) -> Result<()> {
  let mut lst_temp = ctx.block(oldblock)?.preds.clone();
  lst_temp.extend(ctx.block(oldblock)?.pred_exceptions.iter().copied());

  // replace predecessors
  for pred in lst_temp {
    bb::replace_successor(&mut ctx.arena, pred, oldblock, newblock)?;
  }

  // copy exception edges and extend protected ranges
  for hd in ctx.block(oldblock)?.succ_exceptions.clone() {
    bb::add_successor_exception(&mut ctx.arena, newblock, hd)?;
    let range = graph.get_exception_range_mut(hd, oldblock).ok_or_else(|| DecompError::null("exception range not found"))?;
    range.protected_range.push(newblock);
  }

  // replace handler
  for range in graph.exceptions.iter_mut() {
    if range.handler == oldblock {
      range.handler = newblock;
    }
  }

  bb::add_successor(&mut ctx.arena, newblock, oldblock)?;
  let nid = ctx.block(newblock)?.id;
  graph.blocks.add_with_key(newblock, nid);
  if graph.first == oldblock {
    graph.first = newblock;
  }
  Ok(())
}

/// `getAllBasicBlocks(stat)`
fn get_all_basic_blocks(ctx: &Ctx, stat: StatId) -> Result<IndexSet<BlockId>> {
  let mut lst: Vec<StatId> = vec![stat];

  let mut index = 0usize;
  while index < lst.len() {
    let st = *lst.get(index).ok_or_else(|| DecompError::index("statement index"))?;
    if ctx.s(st)?.type_ == StatementType::BasicBlock {
      index += 1;
    } else {
      lst.extend(ctx.stats_of(st)?);
      lst.remove(index);
    }
  }

  let mut res = IndexSet::default();
  for st in lst {
    match &ctx.s(st)?.kind {
      StatKind::BasicBlock(b) => {
        res.insert(b.block);
      }
      _ => return Err(DecompError::class_cast("not a BasicBlockStatement")),
    }
  }
  Ok(res)
}
