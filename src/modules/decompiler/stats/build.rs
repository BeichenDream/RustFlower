//! Statement constructors (`isHead` detection, constructors, `getSimpleCopy`, `initExprents`).

use std::sync::Arc;

use crate::util::IndexSet;

use crate::code::cfg::basic_block::BasicBlock;
use crate::code::code_constants::*;
use crate::code::instruction::InstructionSequence;
use crate::error::{DecompError, Result};
use crate::fernflower::collectors::counter_container as cc;
use crate::ir::ctx::Ctx;
use crate::ir::{BlockId, ExprId, StatId};
use crate::modules::decompiler::dec_helper;
use crate::modules::decompiler::exps::constructors as cons;
use crate::modules::decompiler::exps::ops;
use crate::modules::decompiler::stat_edge::{TYPE_EXCEPTION, TYPE_REGULAR};
use crate::modules::decompiler::stats::*;
use crate::structs::gen::var_type::{CodeType, VarType, VARTYPE_INT};
use crate::structs::struct_class::StructMethod;

impl Ctx {
  /// `new Statement(type)` with an id from the statement counter.
  pub fn new_statement(&mut self, type_: StatementType, kind: StatKind) -> Result<StatId> {
    let id = self.next_stat_id()?;
    Ok(self.arena.add_stat(Statement::new(type_, id, kind)))
  }

  /// `new BasicBlockStatement(block)`
  pub fn new_basic_block_statement(&mut self, block: BlockId) -> Result<StatId> {
    let id = self.block(block)?.id;
    {
      let counter = self.counter_mut()?;
      if id >= counter.get_counter(cc::STATEMENT_COUNTER) {
        counter.set_counter(cc::STATEMENT_COUNTER, id + 1);
      }
    }
    let mut stat = Statement::new(
      StatementType::BasicBlock,
      id,
      StatKind::BasicBlock(BasicBlockData { block, removable_monitorexit: false }),
    );
    if let Some(instr) = self.block(block)?.get_last_instruction() {
      if instr.group == GROUP_JUMP && instr.opcode != OPC_GOTO {
        stat.last_basic_type = LastBasicType::If;
      } else if instr.group == GROUP_SWITCH {
        stat.last_basic_type = LastBasicType::Switch;
      }
    }
    let sid = self.arena.add_stat(stat);
    // monitorenter and monitorexits
    self.build_monitor_flags(sid)?;
    Ok(sid)
  }

  /// `BasicBlockStatement.create()`: an empty basic block with an empty expression list.
  pub fn create_basic_block(&mut self) -> Result<StatId> {
    let id = self.next_stat_id()?;
    let block = self.arena.add_block(BasicBlock::new(id));
    let stat = self.new_basic_block_statement(block)?;
    self.sm(stat)?.exprents = Some(Vec::new());
    Ok(stat)
  }

  /// `replaceWithEmpty()`
  pub fn replace_with_empty(&mut self, stat: StatId) -> Result<StatId> {
    let new_stat = self.create_basic_block()?;
    self.replace_with(stat, new_stat)?;
    Ok(new_stat)
  }

  /// `new DummyExitStatement()`
  pub fn new_dummy_exit(&mut self) -> Result<StatId> {
    self.new_statement(StatementType::DummyExit, StatKind::DummyExit { bytecode: None })
  }

  /// `DummyExitStatement.addBytecodeOffsets`
  pub fn dummy_exit_add_bytecode_offsets(&mut self, stat: StatId, offsets: Option<&crate::util::OffsetSet>) -> Result<()> {
    if let Some(o) = offsets {
      if !o.is_empty() {
        if let StatKind::DummyExit { bytecode } = &mut self.sm(stat)?.kind {
          bytecode.get_or_insert_with(Default::default).extend(o.iter().copied());
        }
      }
    }
    Ok(())
  }

  /// `new RootStatement(head, dummyExit, mt)`
  pub fn new_root(&mut self, head: StatId, dummy_exit: StatId, mt: Arc<StructMethod>) -> Result<StatId> {
    let root = self.new_statement(
      StatementType::Root,
      StatKind::Root(Box::new(RootData {
        dummy_exit,
        mt,
        comment_lines: None,
        add_error_comment: false,
        has_try_catch: false,
        has_loops: false,
        has_switch: false,
      })),
    )?;
    let hid = self.s(head)?.id;
    {
      let r = self.sm(root)?;
      r.first = Some(head);
      r.stats.add_with_key(head, hid);
    }
    self.sm(head)?.parent = Some(root);
    Ok(root)
  }

  /// `RootStatement.addComment(comment, error)`
  pub fn root_add_comment(&mut self, root: StatId, comment: &str, error: bool) -> Result<()> {
    if let Some(r) = self.sm(root)?.as_root_mut() {
      r.comment_lines.get_or_insert_with(IndexSet::default).insert(comment.to_string());
      r.add_error_comment |= error;
    }
    Ok(())
  }

  /// `RootStatement.buildContentFlags()`
  pub fn root_build_content_flags(&mut self, root: StatId) -> Result<()> {
    let (mut tc, mut lp, mut sw) = (false, false, false);
    let mut stack = vec![root];
    while let Some(s) = stack.pop() {
      for st in self.stats_of(s)? {
        stack.push(st);
      }
      match self.s(s)?.type_ {
        StatementType::TryCatch | StatementType::CatchAll => tc = true,
        StatementType::Do => lp = true,
        StatementType::Switch => sw = true,
        _ => {}
      }
    }
    if let Some(r) = self.sm(root)?.as_root_mut() {
      r.has_try_catch |= tc;
      r.has_loops |= lp;
      r.has_switch |= sw;
    }
    Ok(())
  }

  /// `new GeneralStatement(head, statements, post)`
  pub fn new_general(&mut self, head: StatId, statements: &[StatId], post: Option<StatId>) -> Result<StatId> {
    let g = self.new_statement(StatementType::General, StatKind::General { placeholder: false })?;
    let hid = self.s(head)?.id;
    {
      let s = self.sm(g)?;
      s.first = Some(head);
      s.stats.add_with_key(head, hid);
    }
    let mut set: IndexSet<StatId> = statements.iter().copied().collect();
    set.shift_remove(&head);
    for st in set {
      let id = self.s(st)?.id;
      self.sm(g)?.stats.add_with_key(st, id);
    }
    self.sm(g)?.post = post;
    Ok(g)
  }

  /// `new SequenceStatement(lst)`
  pub fn new_sequence(&mut self, lst: &[StatId]) -> Result<StatId> {
    let seq = self.new_statement(StatementType::Sequence, StatKind::Sequence)?;
    let last = *lst.last().ok_or_else(|| DecompError::index("empty sequence"))?;
    let lbt = self.s(last)?.last_basic_type;
    self.sm(seq)?.last_basic_type = lbt;
    for st in lst {
      let id = self.s(*st)?.id;
      self.sm(seq)?.stats.add_with_key(*st, id);
    }
    let first = *self.s(seq)?.stats.first().ok_or_else(|| DecompError::index("empty sequence"))?;
    self.sm(seq)?.first = Some(first);
    Ok(seq)
  }

  /// `new SequenceStatement(head, tail)`
  fn new_sequence_head_tail(&mut self, head: StatId, tail: StatId) -> Result<StatId> {
    let seq = self.new_sequence(&[head, tail])?;
    let lst_succs = self.get_successor_edges(tail, STATEDGE_DIRECT_ALL)?;
    if let Some(edge) = lst_succs.first() {
      let e = self.edge(*edge)?;
      if e.type_ == TYPE_REGULAR && e.destination != head {
        let d = e.destination;
        self.sm(seq)?.post = Some(d);
      }
    }
    Ok(seq)
  }

  /// `SequenceStatement.isHead2Block(head)`
  pub fn sequence_is_head2_block(&mut self, head: StatId) -> Result<Option<StatId>> {
    if self.s(head)?.last_basic_type != LastBasicType::General {
      return Ok(None);
    }
    // at most one outgoing edge
    let lst_succs = self.get_successor_edge_view(head, STATEDGE_DIRECT_ALL)?;
    let edge = match lst_succs.first() {
      Some(e) => *e,
      None => return Ok(None),
    };
    let (etype, stat) = {
      let e = self.edge(edge)?;
      (e.type_, e.destination)
    };
    if etype == TYPE_REGULAR
      && stat != head
      && self.s(stat)?.pred_edges.get(TYPE_REGULAR).len() == 1
      && !self.s(stat)?.is_monitor_enter
      && self.s(stat)?.last_basic_type == LastBasicType::General
      && dec_helper::check_statement_exceptions(self, &[head, stat])?
    {
      return Ok(Some(self.new_sequence_head_tail(head, stat)?));
    }
    Ok(None)
  }

  // --------------------------------------------------------------------------
  // IfStatement
  // --------------------------------------------------------------------------

  fn new_if_empty(&mut self) -> Result<StatId> {
    self.new_statement(StatementType::If, StatKind::If(Box::default()))
  }

  /// `IfStatement.isHead(head)`
  pub fn if_is_head(&mut self, head: StatId) -> Result<Option<StatId>> {
    let hs = self.s(head)?;
    if hs.type_ == StatementType::BasicBlock && hs.last_basic_type == LastBasicType::If {
      let regsize = hs.succ_edges.get(TYPE_REGULAR).len() as i32;
      let mut p: Option<StatId> = None;
      let mut ok = regsize < 2;
      if !ok {
        let mut lst = Vec::new();
        if dec_helper::is_choice_statement(self, head, &mut lst)? {
          p = if lst.is_empty() { None } else { lst.remove(0) };
          let lst: Vec<StatId> = lst.into_iter().flatten().collect();
          for st in &lst {
            if self.s(*st)?.is_monitor_enter {
              return Ok(None);
            }
          }
          ok = dec_helper::check_statement_exceptions(self, &lst)?;
        }
      }
      if ok {
        return Ok(Some(self.new_if_from_head(head, regsize, p)?));
      }
    }
    Ok(None)
  }

  /// `new IfStatement(head, regedges, postst)`
  fn new_if_from_head(&mut self, head: StatId, regedges: i32, postst: Option<StatId>) -> Result<StatId> {
    let this = self.new_if_empty()?;
    let mut regedges = regedges;
    let hid = self.s(head)?.id;
    {
      let s = self.sm(this)?;
      s.first = Some(head);
      s.stats.add_with_key(head, hid);
    }

    let lst_head_succs = self.get_successor_edges(head, STATEDGE_DIRECT_ALL)?;
    let get_succ = |i: usize| -> Result<crate::ir::EdgeId> {
      lst_head_succs.get(i).copied().ok_or_else(|| DecompError::index(format!("Index {} out of bounds", i)))
    };

    let mut ifstat: Option<StatId> = None;
    let mut elsestat: Option<StatId> = None;
    let mut negated = false;
    let mut post: Option<StatId> = None;

    match regedges {
      0 => {}
      1 => {
        let edgeif = get_succ(1)?;
        if self.edge(edgeif)?.type_ != TYPE_REGULAR {
          post = Some(self.edge(get_succ(0)?)?.destination);
        } else {
          post = Some(self.edge(edgeif)?.destination);
          negated = true;
        }
      }
      2 => {
        let mut es = self.edge(get_succ(0)?)?.destination;
        let mut is = self.edge(get_succ(1)?)?.destination;

        let lst_succ = self.get_successor_edges(is, TYPE_REGULAR)?;
        let lst_succ1 = self.get_successor_edges(es, TYPE_REGULAR)?;

        if self.get_predecessor_edges(is, TYPE_REGULAR)?.len() > 1 || lst_succ.len() > 1 {
          post = Some(is);
        } else if self.get_predecessor_edges(es, TYPE_REGULAR)?.len() > 1 || lst_succ1.len() > 1 || lst_succ.is_empty() {
          post = Some(es);
        } else if lst_succ1.is_empty() {
          post = Some(is);
        }

        let mut if_opt = Some(is);
        let mut else_opt = Some(es);
        if if_opt == post {
          if else_opt != post {
            if_opt = else_opt;
            negated = true;
          } else {
            if_opt = None;
          }
          else_opt = None;
        } else if else_opt == post {
          else_opt = None;
        } else {
          post = postst;
        }

        if else_opt.is_none() {
          regedges = 1; // if without else
        }
        ifstat = if_opt;
        elsestat = else_opt;
        let _ = (&mut es, &mut is);
      }
      _ => {}
    }

    let ifedge = get_succ(if negated { 0 } else { 1 })?;
    let elseedge = if regedges == 2 { Some(get_succ(if negated { 1 } else { 0 })?) } else { None };
    let iftype = if regedges == 2 { IFTYPE_IFELSE } else { IFTYPE_IF };

    if iftype == IFTYPE_IF {
      if regedges == 0 {
        let edge = get_succ(0)?;
        self.remove_successor(head, edge)?;
        self.edge_mut(edge)?.source = this;
        self.add_successor(this, edge)?;
      } else if regedges == 1 {
        let edge = get_succ(if negated { 1 } else { 0 })?;
        self.remove_successor(head, edge)?;
      }
    }

    if let Some(s) = ifstat {
      let id = self.s(s)?.id;
      self.sm(this)?.stats.add_with_key(s, id);
    }
    if let Some(s) = elsestat {
      let id = self.s(s)?.id;
      self.sm(this)?.stats.add_with_key(s, id);
    }

    if post == Some(head) {
      post = Some(this);
    }

    let st = self.sm(this)?;
    st.post = post;
    if let Some(d) = st.as_if_mut() {
      d.ifstat = ifstat;
      d.elsestat = elsestat;
      d.negated = negated;
      d.ifedge = Some(ifedge);
      d.elseedge = elseedge;
      d.iftype = iftype;
    }
    Ok(this)
  }

  // --------------------------------------------------------------------------
  // DoStatement
  // --------------------------------------------------------------------------

  fn new_do_empty(&mut self) -> Result<StatId> {
    self.new_statement(
      StatementType::Do,
      StatKind::Do(Box::new(DoData { looptype: DoType::Infinite, init: None, condition: None, inc: None })),
    )
  }

  /// `DoStatement.isHead(head)`
  pub fn do_is_head(&mut self, head: StatId) -> Result<Option<StatId>> {
    let hs = self.s(head)?;
    if hs.last_basic_type == LastBasicType::General && !hs.is_monitor_enter {
      // at most one outgoing edge
      let lst_succs = hs.succ_edges.get(STATEDGE_DIRECT_ALL);
      let edge = match lst_succs.first() {
        Some(e) => Some(self.edge(*e)?),
        None => None,
      };

      // regular loop
      if let Some(e) = edge {
        if e.type_ == TYPE_REGULAR && e.destination == head {
          return Ok(Some(self.new_do_from_head(head)?));
        }
      }

      // continues
      if hs.type_ != StatementType::Do && edge.is_none_or(|e| e.type_ != TYPE_REGULAR) {
        let bh = self.get_basichead(head)?;
        let contains = self.s(head)?.continue_set.contains(&bh);
        if contains {
          return Ok(Some(self.new_do_from_head(head)?));
        }
      }
    }
    Ok(None)
  }

  fn new_do_from_head(&mut self, head: StatId) -> Result<StatId> {
    let this = self.new_do_empty()?;
    let hid = self.s(head)?.id;
    let s = self.sm(this)?;
    s.first = Some(head);
    s.stats.add_with_key(head, hid);
    // post is always null!
    Ok(this)
  }

  // --------------------------------------------------------------------------
  // SwitchStatement
  // --------------------------------------------------------------------------

  fn new_switch_empty(&mut self) -> Result<StatId> {
    self.new_statement(StatementType::Switch, StatKind::Switch(Box::default()))
  }

  /// `SwitchStatement.isHead(head)`
  pub fn switch_is_head(&mut self, head: StatId) -> Result<Option<StatId>> {
    let hs = self.s(head)?;
    if hs.type_ == StatementType::BasicBlock && hs.last_basic_type == LastBasicType::Switch {
      let mut lst = Vec::new();
      if dec_helper::is_choice_statement(self, head, &mut lst)? {
        let post = if lst.is_empty() { None } else { lst.remove(0) };
        let lst: Vec<StatId> = lst.into_iter().flatten().collect();
        for st in &lst {
          if self.s(*st)?.is_monitor_enter {
            return Ok(None);
          }
        }
        if dec_helper::check_statement_exceptions(self, &lst)? {
          return Ok(Some(self.new_switch_from_head(head, post)?));
        }
      }
    }
    Ok(None)
  }

  fn new_switch_from_head(&mut self, head: StatId, poststat: Option<StatId>) -> Result<StatId> {
    let this = self.new_switch_empty()?;
    let hid = self.s(head)?.id;
    {
      let s = self.sm(this)?;
      s.first = Some(head);
      s.stats.add_with_key(head, hid);
    }

    // find post node
    let mut lst_nodes: IndexSet<StatId> = self.get_neighbours(head, TYPE_REGULAR, EdgeDirection::Forward)?.into_iter().collect();

    // cluster nodes
    if let Some(p) = poststat {
      self.sm(this)?.post = Some(p);
      lst_nodes.shift_remove(&p);
    }

    let default_edge = *self
      .get_successor_edges(head, STATEDGE_DIRECT_ALL)?
      .first()
      .ok_or_else(|| DecompError::index("switch head without successors"))?;
    if let Some(d) = self.sm(this)?.as_switch_mut() {
      d.default_edge = Some(default_edge);
    }

    let mut sorted: Vec<(i32, StatId)> = Vec::new();
    for st in lst_nodes {
      sorted.push((self.s(st)?.id, st));
    }
    sorted.sort_by_key(|(id, _)| *id);
    for (id, st) in sorted {
      self.sm(this)?.stats.add_with_key(st, id);
    }
    Ok(this)
  }

  // --------------------------------------------------------------------------
  // SynchronizedStatement
  // --------------------------------------------------------------------------

  pub fn new_synchronized_empty(&mut self) -> Result<StatId> {
    self.new_statement(StatementType::Synchronized, StatKind::Synchronized(Box::default()))
  }

  /// `new SynchronizedStatement(head, body, exc)`
  pub fn new_synchronized(&mut self, head: StatId, body: StatId, exc: StatId) -> Result<StatId> {
    let this = self.new_synchronized_empty()?;
    for st in [head, body, exc] {
      let id = self.s(st)?.id;
      self.sm(this)?.stats.add_with_key(st, id);
    }
    {
      let s = self.sm(this)?;
      s.first = Some(head);
      if let Some(d) = s.as_sync_mut() {
        d.body = Some(body);
      }
    }
    let lst_succs = self.get_successor_edges(body, STATEDGE_DIRECT_ALL)?;
    if let Some(edge) = lst_succs.first() {
      let e = self.edge(*edge)?;
      if e.type_ == TYPE_REGULAR {
        let d = e.destination;
        self.sm(this)?.post = Some(d);
      }
    }
    Ok(this)
  }

  // --------------------------------------------------------------------------
  // CatchStatement
  // --------------------------------------------------------------------------

  fn new_catch_var(&mut self, exception: &str) -> Result<ExprId> {
    let index = self.next_var_index()?;
    let vp = self.cur.var_processor;
    Ok(cons::new_var(self, index, Some(VarType::new(CodeType::Object, 0, Some(exception))), vp, None))
  }

  /// `CatchStatement.isHead(head)`
  pub fn catch_is_head(&mut self, head: StatId) -> Result<Option<StatId>> {
    if self.s(head)?.last_basic_type != LastBasicType::General {
      return Ok(None);
    }

    let mut set_handlers = dec_helper::get_unique_pred_exceptions(self, head)?;
    if set_handlers.is_empty() {
      return Ok(None);
    }

    let mut hnextcount = 0; // either no statements with connection to next, or more than 1
    let mut next: Option<StatId> = None;
    let lst_head_succs = self.get_successor_edges(head, STATEDGE_DIRECT_ALL)?;
    if let Some(e) = lst_head_succs.first() {
      let edge = self.edge(*e)?;
      if edge.type_ == TYPE_REGULAR {
        next = Some(edge.destination);
        hnextcount = 2;
      }
    }

    for &edge in self.get_successor_edge_view(head, TYPE_EXCEPTION)? {
      let (stat, has_exceptions) = {
        let e = self.edge(edge)?;
        (e.destination, e.exceptions.is_some())
      };
      let mut handlerok = true;

      if has_exceptions && set_handlers.contains(&stat) {
        if self.s(stat)?.last_basic_type != LastBasicType::General {
          handlerok = false;
        } else {
          let lst_stat_succs = self.get_successor_edge_view(stat, STATEDGE_DIRECT_ALL)?;
          if let Some(e0) = lst_stat_succs.first() {
            let e = self.edge(*e0)?;
            if e.type_ == TYPE_REGULAR {
              let statn = e.destination;
              match next {
                None => next = Some(statn),
                Some(n) if n != statn => handlerok = false,
                _ => {}
              }
              if handlerok {
                hnextcount += 1;
              }
            }
          }
        }
      } else {
        handlerok = false;
      }

      if !handlerok {
        set_handlers.shift_remove(&stat);
      }
    }

    if hnextcount != 1 && !set_handlers.is_empty() {
      let mut lst = vec![head];
      lst.extend(set_handlers.iter().copied());

      for st in &lst {
        if self.s(*st)?.is_monitor_enter {
          return Ok(None);
        }
      }

      if dec_helper::invalid_head_merge(self, head)? {
        return Ok(None);
      }

      if dec_helper::check_statement_exceptions(self, &lst)? {
        return Ok(Some(self.new_catch(head, next, &set_handlers)?));
      }
    }
    Ok(None)
  }

  fn new_catch(&mut self, head: StatId, next: Option<StatId>, set_handlers: &IndexSet<StatId>) -> Result<StatId> {
    let this = self.new_statement(StatementType::TryCatch, StatKind::TryCatch(Box::default()))?;
    let hid = self.s(head)?.id;
    {
      let s = self.sm(this)?;
      s.first = Some(head);
      s.stats.add_with_key(head, hid);
    }

    for edge in self.get_successor_edges(head, TYPE_EXCEPTION)? {
      let (stat, exceptions) = {
        let e = self.edge(edge)?;
        (e.destination, e.exceptions.clone())
      };
      if set_handlers.contains(&stat) {
        let id = self.s(stat)?.id;
        self.sm(this)?.stats.add_with_key(stat, id);
        let exc = exceptions.unwrap_or_default();
        // FIXME: for now simply the first type. Should get the first common superclass when possible.
        let first = exc.first().cloned().ok_or_else(|| DecompError::index("exception edge without types"))?;
        let var = self.new_catch_var(&first)?;
        if let Some(d) = self.sm(this)?.as_catch_mut() {
          d.exctstrings.push(exc);
          d.vars.push(var);
        }
      }
    }

    if next.is_some() {
      self.sm(this)?.post = next;
    }
    Ok(this)
  }

  // --------------------------------------------------------------------------
  // CatchAllStatement
  // --------------------------------------------------------------------------

  /// `CatchAllStatement.isHead(head)`
  pub fn catch_all_is_head(&mut self, head: StatId) -> Result<Option<StatId>> {
    if self.s(head)?.last_basic_type != LastBasicType::General {
      return Ok(None);
    }

    let set_handlers = dec_helper::get_unique_pred_exceptions(self, head)?;
    if set_handlers.len() != 1 {
      return Ok(None);
    }

    for &edge in self.get_successor_edge_view(head, TYPE_EXCEPTION)? {
      let (exc, no_exceptions) = {
        let e = self.edge(edge)?;
        (e.destination, e.exceptions.is_none())
      };

      if no_exceptions && self.s(exc)?.last_basic_type == LastBasicType::General && set_handlers.contains(&exc) {
        let lst_succs = self.get_successor_edge_view(exc, STATEDGE_DIRECT_ALL)?;
        let regular_first = match lst_succs.first() {
          Some(e) => self.edge(*e)?.type_ == TYPE_REGULAR,
          None => false,
        };
        if lst_succs.is_empty() || !regular_first {
          if self.s(head)?.is_monitor_enter || self.s(exc)?.is_monitor_enter {
            return Ok(None);
          }

          if dec_helper::invalid_head_merge(self, head)? {
            return Ok(None);
          }

          if dec_helper::check_statement_exceptions(self, &[head, exc])? {
            return Ok(Some(self.new_catch_all(head, exc)?));
          }
        }
      }
    }
    Ok(None)
  }

  fn new_catch_all(&mut self, head: StatId, handler: StatId) -> Result<StatId> {
    let this = self.new_statement(StatementType::CatchAll, StatKind::CatchAll(Box::default()))?;
    let hid = self.s(head)?.id;
    let handler_id = self.s(handler)?.id;
    {
      let s = self.sm(this)?;
      s.first = Some(head);
      s.stats.add_with_key(head, hid);
      s.stats.add_with_key(handler, handler_id);
      if let Some(d) = s.as_catch_all_mut() {
        d.handler = Some(handler);
      }
    }

    let lst_succs = self.get_successor_edges(head, STATEDGE_DIRECT_ALL)?;
    if let Some(e0) = lst_succs.first() {
      let e = self.edge(*e0)?;
      if e.type_ == TYPE_REGULAR {
        let d = e.destination;
        self.sm(this)?.post = Some(d);
      }
    }

    let var = self.new_catch_var("java/lang/Throwable")?;
    if let Some(d) = self.sm(this)?.as_catch_all_mut() {
      d.vars.push(var);
    }
    Ok(this)
  }

  // --------------------------------------------------------------------------
  // copies and expression initialization
  // --------------------------------------------------------------------------

  /// `getSimpleCopy()`
  pub fn get_simple_copy(&mut self, stat: StatId) -> Result<StatId> {
    let kind = self.s(stat)?.kind.clone();
    match kind {
      StatKind::BasicBlock(b) => {
        let id = self.next_stat_id()?;
        let mut seq = InstructionSequence::new();
        for instr in self.block(b.block)?.seq.iter() {
          seq.add_instruction(instr.java_clone());
        }
        let mut nb = BasicBlock::new(id);
        nb.seq = seq;
        let block = self.arena.add_block(nb);
        self.new_basic_block_statement(block)
      }
      StatKind::Sequence => self.new_statement(StatementType::Sequence, StatKind::Sequence),
      StatKind::If(d) => {
        let is = self.new_if_empty()?;
        if let Some(nd) = self.sm(is)?.as_if_mut() {
          nd.iftype = d.iftype;
          nd.negated = d.negated;
        }
        Ok(is)
      }
      StatKind::Do(_) => self.new_do_empty(),
      StatKind::Switch(_) => self.new_switch_empty(),
      StatKind::Synchronized(_) => self.new_synchronized_empty(),
      StatKind::TryCatch(d) => {
        let cs = self.new_statement(StatementType::TryCatch, StatKind::TryCatch(Box::default()))?;
        for exc in &d.exctstrings {
          let first = exc.first().cloned().ok_or_else(|| DecompError::index("exception list empty"))?;
          let var = self.new_catch_var(&first)?;
          if let Some(nd) = self.sm(cs)?.as_catch_mut() {
            nd.exctstrings.push(exc.clone());
            nd.vars.push(var);
          }
        }
        Ok(cs)
      }
      StatKind::CatchAll(d) => {
        let cas = self.new_statement(StatementType::CatchAll, StatKind::CatchAll(Box::default()))?;
        let monitor = if d.monitor.is_some() {
          let index = self.next_var_index()?;
          let vp = self.cur.var_processor;
          Some(cons::new_var(self, index, Some(VARTYPE_INT), vp, None))
        } else {
          None
        };
        let var = if !d.vars.is_empty() { Some(self.new_catch_var("java/lang/Throwable")?) } else { None };
        if let Some(nd) = self.sm(cas)?.as_catch_all_mut() {
          nd.is_finally = d.is_finally;
          nd.monitor = monitor;
          nd.vars.extend(var);
        }
        Ok(cas)
      }
      _ => Err(DecompError::runtime("not implemented")),
    }
  }

  /// `initSimpleCopy()`
  pub fn init_simple_copy(&mut self, stat: StatId) -> Result<()> {
    let t = self.s(stat)?.type_;
    let first_child = self.s(stat)?.stats.first().copied();
    match t {
      StatementType::If => {
        let first = first_child.ok_or_else(|| DecompError::index("if copy without children"))?;
        self.sm(stat)?.first = Some(first);
        let lst_succs = self.get_successor_edges(first, STATEDGE_DIRECT_ALL)?;
        let (iftype, negated) = {
          let d = self.s(stat)?.as_if().ok_or_else(|| DecompError::class_cast("not an if"))?;
          (d.iftype, d.negated)
        };
        let ifedge = *lst_succs
          .get(if iftype == IFTYPE_IF || negated { 0 } else { 1 })
          .ok_or_else(|| DecompError::index("if copy edge"))?;
        let stats = self.stats_of(stat)?;
        let ifstat = stats.get(1).copied();
        let (elseedge, elsestat) = if iftype == IFTYPE_IFELSE {
          (Some(*lst_succs.get(if negated { 1 } else { 0 }).ok_or_else(|| DecompError::index("if copy edge"))?), stats.get(2).copied())
        } else {
          (None, None)
        };
        if let Some(d) = self.sm(stat)?.as_if_mut() {
          d.ifedge = Some(ifedge);
          if stats.len() > 1 {
            d.ifstat = ifstat;
          }
          if iftype == IFTYPE_IFELSE {
            d.elseedge = elseedge;
            d.elsestat = elsestat;
          }
        }
      }
      StatementType::Switch => {
        let first = first_child.ok_or_else(|| DecompError::index("switch copy without children"))?;
        self.sm(stat)?.first = Some(first);
        let default_edge = *self.get_successor_edges(first, STATEDGE_DIRECT_ALL)?.first().ok_or_else(|| DecompError::index("switch copy edge"))?;
        if let Some(d) = self.sm(stat)?.as_switch_mut() {
          d.default_edge = Some(default_edge);
        }
        crate::modules::decompiler::stats::switch_stat::sort_edges_and_nodes(self, stat)?;
      }
      StatementType::Synchronized => {
        let stats = self.stats_of(stat)?;
        let s = self.sm(stat)?;
        s.first = stats.first().copied();
        if let Some(d) = s.as_sync_mut() {
          d.body = stats.get(1).copied();
        }
      }
      StatementType::CatchAll => {
        let stats = self.stats_of(stat)?;
        let s = self.sm(stat)?;
        s.first = stats.first().copied();
        if let Some(d) = s.as_catch_all_mut() {
          d.handler = stats.get(1).copied();
        }
      }
      _ => {
        if let Some(f) = first_child {
          self.sm(stat)?.first = Some(f);
        }
      }
    }
    Ok(())
  }

  /// `initExprents()`
  pub fn init_exprents(&mut self, stat: StatId) -> Result<()> {
    let t = self.s(stat)?.type_;
    match t {
      StatementType::If => {
        let first = self.first(stat)?;
        let ifexpr = self
          .sm(first)?
          .exprents
          .as_mut()
          .and_then(|e| e.pop())
          .ok_or_else(|| DecompError::index("if head block has no expressions"))?;
        let negated = self.s(stat)?.as_if().map(|d| d.negated).unwrap_or(false);
        let head = if negated {
          let copy = ops::copy(self, ifexpr)?;
          crate::modules::decompiler::exps::if_::negate_if(self, copy)?;
          copy
        } else {
          ifexpr
        };
        if let Some(d) = self.sm(stat)?.as_if_mut() {
          d.head = Some(head);
        }
      }
      StatementType::Switch => {
        let first = self.first(stat)?;
        let swexpr = self
          .sm(first)?
          .exprents
          .as_mut()
          .and_then(|e| e.pop())
          .ok_or_else(|| DecompError::index("switch head block has no expressions"))?;
        if let Some(sh) = self.em(swexpr)?.as_switch_head_mut() {
          sh.case_values_from = Some(stat);
        }
        if let Some(d) = self.sm(stat)?.as_switch_mut() {
          d.head = Some(swexpr);
        }
      }
      StatementType::Synchronized => {
        let first = self.first(stat)?;
        let head = self
          .sm(first)?
          .exprents
          .as_mut()
          .and_then(|e| e.pop())
          .ok_or_else(|| DecompError::index("synchronized head block has no expressions"))?;
        if let Some(d) = self.sm(stat)?.as_sync_mut() {
          d.head = Some(head);
        }
      }
      _ => {}
    }
    Ok(())
  }
}
