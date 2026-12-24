//! Port of `VarDefinitionHelper`: placement of variable definitions, variable merging, LVT
//! propagation, final analysis and clashing name remapping.

use std::borrow::Cow;
use std::collections::VecDeque;
use foldhash::{HashMap, HashMapExt, HashSet, HashSetExt};
use std::sync::Arc;

use crate::util::{IndexMap, IndexSet};

use crate::code::code_constants::{ACC_STATIC, ACC_SYNTHETIC};
use crate::error::{DecompError, ErrorKind, Result};
use crate::fernflower::classes_processor::NodeType;
use crate::fernflower::decompiler_context::{self, instance_of};
use crate::fernflower::extern_::preferences as prefs;
use crate::fernflower::extern_::variable_naming::RenameInput;
use crate::ir::ctx::Ctx;
use crate::ir::{ExprId, NodeId, StatId, VarProcId, WrapperId};
use crate::modules::decompiler::exps::constructors as cons;
use crate::modules::decompiler::exps::{ops, var, ExprKind};
use crate::modules::decompiler::sforms::sforms_constructor::SFormsConstructor;
use crate::modules::decompiler::stack_vars_processor;
use crate::modules::decompiler::stat_edge::TYPE_REGULAR;
use crate::modules::decompiler::stats::{switch_stat, DoType, StatKind, StatementType};
use crate::modules::decompiler::type_names;
use crate::modules::decompiler::vars::var_processor::FinalType;
use crate::modules::decompiler::vars::var_version_pair::VarVersionPair;
use crate::structs::attr::LocalVariable;
use crate::structs::gen::descriptor::MethodDescriptor;
use crate::structs::gen::var_type::{self as vt, CodeType, TypeFamily, VarType, VARTYPE_CLASS, VARTYPE_NULL, VARTYPE_STRING};
use crate::structs::struct_class::StructMethod;
use crate::util::depth;
use crate::util::interpreter_util::make_unique_key;
use crate::util::java_hash::{JavaHashMap, JavaHashSet};

/// `VarProcessor.setVarDefinitions(root)`
pub fn set_var_definitions(ctx: &mut Ctx, vp: VarProcId, root: StatId) -> Result<()> {
  ctx.varproc_mut(vp)?.map_var_names = HashMap::new();
  let mt = ctx.varproc(vp)?.method.clone();
  let mut var_def = VarDefinitionHelper::new(ctx, root, mt, vp, true)?;
  var_def.set_var_definitions(ctx)?;
  let names = var_def.clashing_names.clone();
  ctx.varproc_mut(vp)?.clashing_names.extend(names);
  Ok(())
}

/// `VarProcessor.setDebugVarNames(root, mapDebugVarNames)`
pub fn set_debug_var_names(ctx: &mut Ctx, vp: VarProcId, root: StatId, map_debug_var_names: &HashMap<VarVersionPair, String>) -> Result<()> {
  let map_original_var_indices = match &ctx.varproc(vp)?.var_versions {
    None => return Ok(()),
    Some(v) => v.map_original_var_indices.clone(),
  };

  let mut list_vars = ctx.varproc(vp)?.var_name_keys_java_order();
  list_vars.sort_by_key(|p| p.var);

  let method = ctx.varproc(vp)?.method.clone();
  let root_mt = ctx.s(root)?.as_root().map(|r| r.mt.clone()).ok_or_else(|| DecompError::class_cast("not a RootStatement"))?;
  // keys may be `null` names, as in Java
  let mut map_names: HashMap<Option<String>, i32> = HashMap::new();

  for pair in list_vars {
    let mut name: Option<String> = ctx.varproc(vp)?.map_var_names.get(&pair).cloned().flatten();

    let mut lvt_name = false;
    if let Some(key) = map_original_var_indices.get(&pair.var) {
      if let Some(debug_name) = map_debug_var_names.get(key) {
        if crate::util::text_util::is_valid_identifier(debug_name, method.bytecode_version.has_enums(), root_mt.has_modifier(crate::code::code_constants::ACC_STATIC)) {
          name = Some(debug_name.clone());
          lvt_name = true;
        }
      }
    }

    let counter = match map_names.get(&name) {
      None => 0,
      Some(c) => c + 1,
    };
    map_names.insert(name.clone(), counter);

    if counter > 0 && !lvt_name {
      // `name += counter` (string concatenation turns `null` into "null")
      name = Some(format!("{}{}", name.as_deref().unwrap_or("null"), counter));
    }

    ctx.varproc_mut(vp)?.set_var_name_opt(pair, name);
  }

  // Re-run name clashing analysis
  rerun_clashing(ctx, vp, root)
}

/// `VarProcessor.rerunClashing(root)`
pub fn rerun_clashing(ctx: &mut Ctx, vp: VarProcId, root: StatId) -> Result<()> {
  let mt = ctx.varproc(vp)?.method.clone();
  let mut var_def = VarDefinitionHelper::new(ctx, root, mt.clone(), vp, false)?;
  var_def.remap_clashing_names(ctx, root, &mt)?;

  let params = ctx.varproc(vp)?.params.clone();
  for (k, v) in var_def.clashing_names.clone() {
    if !params.contains(&k) {
      ctx.varproc_mut(vp)?.clashing_names.insert(k, v);
    }
  }
  Ok(())
}

/// A `VarExprent` identified by object identity (`VarID`).
type VarId = ExprId;

/// `VarInMethod`: a variable version in a given method.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct VarInMethod {
  pair: VarVersionPair,
  mt: usize,
}

fn method_identity(mt: &Arc<StructMethod>) -> usize {
  Arc::as_ptr(mt) as usize
}

/// Elements of `getSequentialObjects` (statement expressions first, then sub statements).
#[derive(Debug, Clone, Copy)]
enum SeqObj {
  Expr(ExprId),
  Stat(StatId),
}

fn sequential_objects(ctx: &Ctx, stat: StatId) -> Result<Vec<SeqObj>> {
  let mut lst: Vec<SeqObj> = ctx.get_stat_exprents(stat)?.into_iter().map(SeqObj::Expr).collect();
  lst.extend(ctx.stats_of(stat)?.into_iter().map(SeqObj::Stat));
  Ok(lst)
}

/// Target list of a new variable definition.
#[derive(Debug, Clone, Copy)]
enum DefList {
  VarDefinitions(StatId),
  Exprents(StatId),
}

pub struct VarDefinitionHelper {
  map_var_def_statements: JavaHashMap<i32, StatId>,
  /// statement.id, defined vars
  map_statement_vars: HashMap<i32, JavaHashSet<i32>>,
  impl_def_vars: HashSet<i32>,
  varproc: VarProcId,
  root: StatId,
  mt: Arc<StructMethod>,
  pub clashing_names: HashMap<VarVersionPair, String>,
}

fn pair_of(ctx: &Ctx, e: ExprId) -> Result<VarVersionPair> {
  ctx.e(e)?.as_var().map(|v| v.var_version_pair()).ok_or_else(|| DecompError::class_cast("not a VarExprent"))
}

fn set_var_name(ctx: &mut Ctx, vp: VarProcId, pair: VarVersionPair, name: &str) -> Result<()> {
  ctx.varproc_mut(vp)?.set_var_name(pair, name);
  Ok(())
}

impl VarDefinitionHelper {
  pub fn new(ctx: &mut Ctx, root: StatId, mt: Arc<StructMethod>, varproc: VarProcId, run: bool) -> Result<Self> {
    let mut this = VarDefinitionHelper {
      map_var_def_statements: JavaHashMap::new(),
      map_statement_vars: HashMap::new(),
      impl_def_vars: HashSet::new(),
      varproc,
      root,
      mt,
      clashing_names: HashMap::new(),
    };

    // If we are asking for a pure invocation, don't run the analysis
    if !run {
      return Ok(this);
    }

    let thisvar = !this.mt.has_modifier(ACC_STATIC);
    let md = MethodDescriptor::parse(&this.mt.descriptor)?;

    let mut paramcount = if thisvar { 1 } else { 0 };
    paramcount += md.params.len();

    let method_parameters = if decompiler_context::get_option(prefs::USE_METHOD_PARAMETERS) {
      this.mt.attributes.method_parameters().map(|v| v.to_vec())
    } else {
      None
    };

    // method parameters are implicitly defined
    let mut varindex: i32 = 0;
    let mut param_index = 0usize;
    for i in 0..paramcount {
      this.impl_def_vars.insert(varindex);
      let vpp = VarVersionPair::new(varindex, 0);
      if varindex != 0 || !thisvar {
        let vpm = ctx.varproc_mut(varproc)?;
        let name = match &method_parameters {
          Some(mp) if param_index < mp.len() => {
            // entries without a name (e.g. mandated parameters) give a `null` name
            let n = mp.get(param_index).and_then(|e| e.name.clone());
            param_index += 1;
            vpm.var_names_collector.get_free_name_opt(n.as_deref())
          }
          _ => Some(vpm.var_names_collector.get_free_name_index(varindex)),
        };
        vpm.set_var_name_opt(vpp, name);
      }

      if thisvar {
        if i == 0 {
          varindex += 1;
        } else {
          varindex += md.params.get(i - 1).map(|p| p.stack_size).ok_or_else(|| DecompError::index("parameter index"))?;
        }
      } else {
        varindex += md.params.get(i).map(|p| p.stack_size).ok_or_else(|| DecompError::index("parameter index"))?;
      }
    }

    if thisvar {
      let current_class = ctx.cur.class.clone().ok_or_else(|| DecompError::null("no current class"))?;
      let vpm = ctx.varproc_mut(varproc)?;
      vpm.this_vars.insert(VarVersionPair::new(0, 0), current_class.qualified_name.clone());
      vpm.set_var_name(VarVersionPair::new(0, 0), "this");
      vpm.var_names_collector.add_name("this");
    }

    this.merge_vars_root(ctx, root)?;

    // catch variables are implicitly defined
    let mut stack: VecDeque<StatId> = VecDeque::new();
    stack.push_back(root);
    while let Some(st) = stack.pop_front() {
      if let Some(lst_vars) = ctx.get_implicitly_defined_vars(st)? {
        for v in lst_vars {
          let index = ctx.e(v)?.as_var().map(|x| x.index).ok_or_else(|| DecompError::class_cast("not a VarExprent"))?;
          this.impl_def_vars.insert(index);
          let pair = pair_of(ctx, v)?;
          let vpm = ctx.varproc_mut(varproc)?;
          let name = vpm.var_names_collector.get_free_name_index(index);
          vpm.set_var_name(pair, &name);
          if let Some(x) = ctx.em(v)?.as_var_mut() {
            x.definition = true;
          }
        }
      }
      stack.extend(ctx.stats_of(st)?);
    }

    this.init_statement(ctx, root)?;
    Ok(this)
  }

  /// `setVarDefinitions()`
  pub fn set_var_definitions(&mut self, ctx: &mut Ctx) -> Result<()> {
    let entries: Vec<(i32, StatId)> = self.map_var_def_statements.iter().map(|(k, v)| (*k, *v)).collect();
    for (index, stat0) in entries {
      let mut stat = stat0;

      if self.impl_def_vars.contains(&index) {
        // already implicitly defined
        continue;
      }

      {
        let vpm = ctx.varproc_mut(self.varproc)?;
        let name = vpm.var_names_collector.get_free_name_index(index);
        vpm.set_var_name(VarVersionPair::new(index, 0), &name);
      }

      // special case for
      if let Some(d) = ctx.s(stat)?.as_do().cloned() {
        if d.looptype == DoType::For {
          if let Some(init) = d.init {
            if set_definition(ctx, init, index)? {
              continue;
            }
          }
          let cond = d.condition.ok_or_else(|| DecompError::null("for loop without condition"))?;
          let inc = d.inc.ok_or_else(|| DecompError::null("for loop without increment"))?;
          for v in get_all_vars(ctx, &[cond, inc])? {
            if ctx.e(v)?.as_var().map(|x| x.index) == Some(index) {
              stat = ctx.s(stat)?.parent.ok_or_else(|| DecompError::null("statement without parent"))?;
              break;
            }
          }
        } else if d.looptype == DoType::ForEach {
          if let Some(init) = d.init {
            if ctx.e(init)?.as_var().map(|x| x.index) == Some(index) {
              if let Some(x) = ctx.em(init)?.as_var_mut() {
                x.definition = true;
              }
              continue;
            }
          }
        }
      }

      let first = self.find_first_block(ctx, stat, index)?;

      let lst = match first {
        None => DefList::VarDefinitions(stat),
        Some(f) if ctx.s(f)?.exprents.is_none() => DefList::VarDefinitions(f),
        Some(f) => DefList::Exprents(f),
      };
      let items: Vec<ExprId> = match lst {
        DefList::VarDefinitions(s) => ctx.s(s)?.var_definitions.clone(),
        DefList::Exprents(s) => ctx.s(s)?.exprents.clone().unwrap_or_default(),
      };

      let mut defset = false;

      // search for the first assignment to var [index]
      let mut addindex = 0usize;
      for expr in &items {
        if set_definition(ctx, *expr, index)? {
          defset = true;
          break;
        }
        let mut foundvar = false;
        for exp in ops::get_all_exprents_rec(ctx, *expr, true)? {
          if ctx.e(exp)?.as_var().map(|x| x.index) == Some(index) {
            foundvar = true;
            break;
          }
        }
        if foundvar {
          break;
        }
        addindex += 1;
      }

      if !defset {
        let t = ctx.varproc(self.varproc)?.get_var_type(VarVersionPair::new(index, 0));
        let v = cons::new_var(ctx, index, t, Some(self.varproc), None);
        if let Some(x) = ctx.em(v)?.as_var_mut() {
          x.definition = true;
        }

        if let Some(lvt) = find_lvt_stat(ctx, index, stat)? {
          var::set_lvt(ctx, v, Some(lvt))?;
        }

        match lst {
          DefList::VarDefinitions(s) => ctx.sm(s)?.var_definitions.insert(addindex, v),
          DefList::Exprents(s) => {
            let l = ctx.sm(s)?.exprents.as_mut().ok_or_else(|| DecompError::null("statement without expressions"))?;
            l.insert(addindex, v);
          }
        }
      }
    }

    let root = self.root;
    self.merge_vars_root(ctx, root)?;
    self.propagate_lvts(ctx, root)?;
    let mut un_initialized = HashSet::new();
    set_non_final(ctx, root, &mut un_initialized)?;
    let mt = self.mt.clone();
    self.remap_clashing_names(ctx, root, &mt)
  }

  fn find_first_block(&self, ctx: &Ctx, stat: StatId, varindex: i32) -> Result<Option<StatId>> {
    let mut stack: VecDeque<StatId> = VecDeque::new();
    stack.push_back(stat);

    let mut guard = 0usize;
    while let Some(st) = stack.pop_front() {
      guard += 1;
      if guard > ctx.arena.stats.len() * 4 + 16 {
        return Err(DecompError::illegal_state("findFirstBlock does not terminate"));
      }
      let id = ctx.s(st)?.id;
      let contains = stack.is_empty() || self.map_statement_vars.get(&id).ok_or_else(|| DecompError::null("statement vars not initialized"))?.contains(&varindex);
      if !contains {
        continue;
      }
      if ctx.is_labeled(st)? && !stack.is_empty() {
        return Ok(Some(st));
      }

      if ctx.s(st)?.exprents.is_some() {
        return Ok(Some(st));
      }
      stack.clear();

      match ctx.s(st)?.type_ {
        StatementType::Sequence => {
          for (k, s) in ctx.stats_of(st)?.into_iter().enumerate() {
            stack.insert(k, s);
          }
        }
        StatementType::If | StatementType::Root | StatementType::Switch | StatementType::Synchronized => {
          stack.push_back(ctx.first(st)?);
        }
        _ => return Ok(Some(st)),
      }
    }
    Ok(None)
  }

  fn init_statement(&mut self, ctx: &mut Ctx, stat: StatId) -> Result<JavaHashSet<i32>> {
    let _g = depth::guard()?;
    let mut map_count: JavaHashMap<i32, i32> = JavaHashMap::new();

    let condlst: Vec<ExprId> = if ctx.s(stat)?.exprents.is_none() {
      // recurse on children statements
      let mut child_vars: Vec<i32> = Vec::new();
      let mut curr_vars: Vec<ExprId> = Vec::new();

      for st in ctx.stats_of(stat)? {
        let set = self.init_statement(ctx, st)?;
        child_vars.extend(set.iter().copied());

        match &ctx.s(st)?.kind {
          StatKind::Do(d) => {
            if d.looptype != DoType::For && d.looptype != DoType::ForEach && d.looptype != DoType::Infinite {
              curr_vars.push(d.condition.ok_or_else(|| DecompError::null("loop without condition"))?);
            }
          }
          StatKind::CatchAll(d)
            if d.is_finally => {
              if let Some(m) = d.monitor {
                curr_vars.push(m);
              }
            }
          _ => {}
        }
      }

      curr_vars.extend(ctx.get_stat_exprents(stat)?);

      // children statements
      for index in child_vars {
        let count = map_count.get(&index).copied().unwrap_or(0);
        map_count.insert(index, count + 1);
      }

      get_all_vars(ctx, &curr_vars)?
    } else {
      let exprs = ctx.s(stat)?.exprents.clone().unwrap_or_default();
      get_all_vars(ctx, &exprs)?
    };

    // this statement
    for v in condlst {
      let index = ctx.e(v)?.as_var().map(|x| x.index).ok_or_else(|| DecompError::class_cast("not a VarExprent"))?;
      map_count.insert(index, 2);
    }

    let set = JavaHashSet::copy_of(map_count.keys().copied(), map_count.len());

    // put all variables defined in this statement into the set
    for (k, v) in map_count.iter() {
      if *v > 1 {
        self.map_var_def_statements.insert(*k, stat);
      }
    }

    let id = ctx.s(stat)?.id;
    self.map_statement_vars.insert(id, set.clone());
    Ok(set)
  }

  fn populate_type_bounds(&self, ctx: &mut Ctx) -> Result<()> {
    let mut stack: VecDeque<StatId> = VecDeque::new();
    stack.push_back(self.root);

    while let Some(st) = stack.pop_front() {
      if let Some(exprents) = ctx.s(st)?.exprents.clone() {
        let mut exps: VecDeque<ExprId> = exprents.into_iter().collect();
        while let Some(exp) = exps.pop_front() {
          let (instance, target) = match &ctx.e(exp)?.kind {
            ExprKind::Invocation(inv) => (inv.instance, Some(inv.classname.to_string())),
            ExprKind::Field(f) => (f.instance, Some(f.classname.to_string())),
            ExprKind::Exit(x) => {
              if x.exit_type == crate::modules::decompiler::exps::ExitType::Return {
                (x.value, x.ret_type.value.as_deref().map(|s| s.to_string()))
              } else {
                (None, None)
              }
            }
            _ => {
              exps.extend(ops::get_all_exprents(ctx, exp)?);
              continue;
            }
          };

          //This is dirty, but if we don't then too many things become object...
          if target.as_deref() == Some("java/lang/Object") {
            continue;
          }

          let instance = match instance {
            Some(i) if ctx.e(i)?.is_var() => i,
            _ => continue,
          };
          let key = pair_of(ctx, instance)?;
          let new_type = VarType::new(CodeType::Object, 0, target.as_deref());
          let tp = &mut ctx
            .varproc_mut(self.varproc)?
            .var_versions
            .as_mut()
            .ok_or_else(|| DecompError::null("var versions not processed"))?
            .type_processor;
          let old_max = tp.upper_bounds.get(&key).cloned();

          if old_max.as_ref() != Some(&new_type) {
            match &old_max {
              Some(om) if om.type_ == CodeType::Object => {
                // If the old min is an instanceof the new target, EXA: List -> ArrayList
                if instance_of(new_type.val(), om.val()) {
                  tp.upper_bounds.insert(key, new_type);
                }
              }
              _ => {
                tp.upper_bounds.insert(key, new_type);
              }
            }
          }
        }
      }

      stack.extend(ctx.stats_of(st)?);
    }
    Ok(())
  }

  fn get_var_exprent_sources(&self, ctx: &mut Ctx) -> Result<Option<IndexMap<VarId, IndexSet<VarId>>>> {
    // Do an ssau analysis to find the sources of variables
    let mut ssau = SFormsConstructor::new_ssau().without_read_counts();
    if let Err(e) = ssau.split_variables(ctx, self.root, &self.mt) {
      if e.kind == ErrorKind::NullPointer {
        // Can happen when something is wrong with variables ...
        stack_vars_processor::set_versions_to_null(ctx, self.root)?;
        return Ok(None);
      }
      return Err(e);
    }

    let mut lookup: HashMap<VarVersionPair, VarId> = HashMap::new();
    find_all_var_exprents(ctx, self.root, &mut lookup)?;

    let mut sources: IndexMap<VarId, IndexSet<VarId>> = IndexMap::default();
    let graph = &ssau.ssau()?.ssu_versions;
    for (_, n) in graph.nodes.iter() {
      let node = graph.node(*n)?;
      let target = match lookup.get(&node.as_pair()) {
        Some(t) => *t,
        None => continue,
      };

      let mut source_vars: IndexSet<VarId> = IndexSet::default();
      for pred in &node.predecessors {
        if let Some(source) = lookup.get(&graph.node(*pred)?.as_pair()) {
          source_vars.insert(*source);
        }
      }

      if let Some(ph) = node.phantom_node {
        if let Some(source) = lookup.get(&graph.node(ph)?.as_pair()) {
          source_vars.insert(*source);
        }
      }

      if !source_vars.is_empty() {
        sources.insert(target, source_vars);
      }
    }

    stack_vars_processor::set_versions_to_null(ctx, self.root)?;
    Ok(Some(sources))
  }

  fn compare_var_exprent_sources(
    &self,
    ctx: &mut Ctx,
    old_sources: &IndexMap<VarId, IndexSet<VarId>>,
    new_sources: Option<&IndexMap<VarId, IndexSet<VarId>>>,
  ) -> Result<()> {
    let new_sources = match new_sources {
      Some(n) => n,
      None => return Ok(()),
    };

    for (k, old_set) in old_sources {
      // Check if sets match
      let same = match new_sources.get(k) {
        Some(ns) => ns.len() == old_set.len() && ns.iter().all(|x| old_set.contains(x)),
        None => false,
      };
      if !same {
        let msg = format!("$VF: Variable merging failed for merge {}. Code has semantic differences!", var_exprent_to_string(ctx, *k)?);
        ctx.root_add_comment(self.root, &msg, false)?;
      }
    }

    for k in new_sources.keys() {
      if !old_sources.contains_key(k) {
        let msg = format!("$VF: Variable merging added a var? {}", var_exprent_to_string(ctx, *k)?);
        ctx.root_add_comment(self.root, &msg, false)?;
      }
    }
    Ok(())
  }

  /// `mergeVars(RootStatement)`
  fn merge_vars_root(&mut self, ctx: &mut Ctx, stat: StatId) -> Result<()> {
    // Always empty dua!
    let mut parent: HashMap<Option<i32>, VarVersionPair> = HashMap::new();
    let md = MethodDescriptor::parse(&self.mt.descriptor)?;

    let mut index: i32 = 0;
    // this var
    if !self.mt.has_modifier(ACC_STATIC) {
      parent.insert(Some(index), VarVersionPair::new(index, 0));
      index += 1;
    }

    for p in md.params.iter() {
      parent.insert(Some(index), VarVersionPair::new(index, 0));
      index += p.stack_size;
    }

    self.populate_type_bounds(ctx)?;

    let sources = if decompiler_context::get_option(prefs::VERIFY_PRE_POST_VARIABLE_MERGES) {
      self.get_var_exprent_sources(ctx)?
    } else {
      None
    };

    let mut denylist: HashMap<VarVersionPair, VarVersionPair> = HashMap::new();
    let mut remap = self.merge_vars(ctx, stat, &parent, &mut HashMap::new(), &denylist)?;
    let mut guard = 0usize;
    while let Some((from, to)) = remap {
      if !self.remap_var_stat(ctx, stat, from, to)? {
        denylist.insert(from, to);
      }

      remap = self.merge_vars(ctx, stat, &parent, &mut HashMap::new(), &denylist)?;
      guard += 1;
      if guard > 1_000_000 {
        return Err(DecompError::illegal_state("variable merging does not terminate"));
      }
    }

    if let Some(s) = sources {
      let new_sources = self.get_var_exprent_sources(ctx)?;
      self.compare_var_exprent_sources(ctx, &s, new_sources.as_ref())?;
    }
    Ok(())
  }

  fn var_type_of(&self, ctx: &Ctx, pair: VarVersionPair) -> Result<VarType> {
    ctx.varproc(self.varproc)?
      .get_var_type(pair)
      .ok_or_else(|| DecompError::illegal_state("Assertion failed: Var types not processed! Is the graph broken?"))
  }

  fn merge_vars(
    &mut self,
    ctx: &mut Ctx,
    stat: StatId,
    parent: &HashMap<Option<i32>, VarVersionPair>,
    leaked: &mut HashMap<Option<i32>, VarVersionPair>,
    denylist: &HashMap<VarVersionPair, VarVersionPair>,
  ) -> Result<Option<(VarVersionPair, VarVersionPair)>> {
    let _g = depth::guard()?;
    let mut this_vars = Cow::Borrowed(parent);

    let defs = ctx.s(stat)?.var_definitions.clone();
    for (x, exp) in defs.iter().enumerate() {
      let v = match ctx.e(*exp)?.as_var() {
        Some(v) => v.clone(),
        None => continue,
      };
      match ctx.varproc(self.varproc)?.get_var_original_index(v.index) {
        Some(index) => {
          if let Some(target) = this_vars.get(&Some(index)).copied() {
            ctx.sm(stat)?.var_definitions.remove(x);
            return Ok(Some((v.var_version_pair(), target)));
          }
          this_vars.to_mut().insert(Some(index), v.var_version_pair());
          leaked.insert(Some(index), v.var_version_pair());
        }
        None => {
          let root = ctx.get_top_parent(stat)?;
          ctx.root_add_comment(root, "$VF: One or more variable merging failures!", true)?;
        }
      }
    }

    // These are the type of statements that leak vars
    let leaks = matches!(ctx.s(stat)?.type_, StatementType::BasicBlock | StatementType::General | StatementType::Root | StatementType::Sequence);

    if ctx.s(stat)?.exprents.is_none() {
      let objs = sequential_objects(ctx, stat)?;
      for (i, obj) in objs.iter().enumerate() {
        match obj {
          SeqObj::Stat(st) => {
            let st = *st;
            let mut leaked_n: HashMap<Option<i32>, VarVersionPair> = HashMap::new();
            if let Some(remap) = self.merge_vars(ctx, st, &this_vars, &mut leaked_n, denylist)? {
              return Ok(Some(remap));
            }

            if !leaked_n.is_empty() {
              let s = ctx.s(stat)?;
              match &s.kind {
                StatKind::If(d) => {
                  if Some(st) == d.ifstat || Some(st) == d.elsestat {
                    // Force no leaking at the end of if blocks
                    leaked_n.clear();
                  } else if Some(st) == s.first {
                    //First is outside the scope so leak!
                    leaked.extend(leaked_n.iter().map(|(k, v)| (*k, *v)));
                  }
                }
                StatKind::Switch(_) | StatKind::Synchronized(_) => {
                  if Some(st) == s.first {
                    leaked.extend(leaked_n.iter().map(|(k, v)| (*k, *v)));
                  } else {
                    leaked_n.clear();
                  }
                }
                StatKind::TryCatch(_) | StatKind::CatchAll(_) => {
                  // Catches can't leak anything
                  leaked_n.clear();
                }
                _ => {}
              }
              if !leaked_n.is_empty() {
                this_vars.to_mut().extend(leaked_n);
              }
            }
          }
          SeqObj::Expr(e) => {
            let ret = if leaks {
              self.process_exprent(ctx, *e, &mut this_vars, Some(leaked), denylist)?
            } else {
              self.process_exprent(ctx, *e, &mut this_vars, None, denylist)?
            };
            if let Some((k, v)) = ret {
              if is_var_read_first_stat(ctx, v, stat, i + 1, &[])? {
                let t1 = self.var_type_of(ctx, k)?;
                let t2 = self.var_type_of(ctx, v)?;
                if t1.higher_equal_in_lattice_than(&t2) || t2.higher_equal_in_lattice_than(&t1) {
                  return Ok(Some((k, v)));
                }
              }
            }
          }
        }
      }
    } else {
      let exps = ctx.s(stat)?.exprents.as_deref().unwrap_or_default();
      for (i, exp) in exps.iter().enumerate() {
        let ret = if leaks {
          self.process_exprent(ctx, *exp, &mut this_vars, Some(leaked), denylist)?
        } else {
          self.process_exprent(ctx, *exp, &mut this_vars, None, denylist)?
        };
        let (k, v) = match ret {
          Some(r) => r,
          None => continue,
        };
        if is_var_read_first_stat(ctx, v, stat, i + 1, &[])? {
          continue;
        }
        // TODO: this is where seperate int and bool types are merged
        let t1 = self.var_type_of(ctx, k)?;
        let t2 = self.var_type_of(ctx, v)?;

        if t1.higher_equal_in_lattice_than(&t2) || t2.higher_equal_in_lattice_than(&t1) {
          // TODO: this only checks for totally disjoint types, there are instances where merging is incorrect with primitives
          let mut ok = true;
          if decompiler_context::get_option(prefs::VERIFY_VARIABLE_MERGES) {
            if let Some(assign) = ctx.e(*exp)?.as_assignment() {
              if let Some(lv) = ctx.e(assign.left)?.as_var() {
                if lv.index == k.var {
                  // Matched: var<ret.key.idx> = ...
                  let check_assign = !ops::contains_var(ctx, assign.right, v)?;
                  // What we're remapping to is used in the rhs! We need to iterate down the scope tree to make sure the old var isn't used anywhere else.
                  let p = identify_parent(ctx, stat)?;
                  if is_var_read_remote(ctx, p, k, check_assign, &[stat])? {
                    // The var is used elsewhere, we can't remap it
                    ok = false;
                  }
                }
              }
            }
          }

          if ok {
            return Ok(Some((k, v)));
          }
        }
      }
    }
    // We made it with no remaps!!!!!!!
    Ok(None)
  }

  fn process_exprent(
    &self,
    ctx: &Ctx,
    exp: ExprId,
    this_vars: &mut Cow<'_, HashMap<Option<i32>, VarVersionPair>>,
    leaked: Option<&mut HashMap<Option<i32>, VarVersionPair>>,
    denylist: &HashMap<VarVersionPair, VarVersionPair>,
  ) -> Result<Option<(VarVersionPair, VarVersionPair)>> {
    let v = match &ctx.e(exp)?.kind {
      ExprKind::Assignment(a) => match ctx.e(a.left)?.as_var() {
        Some(v) => v,
        None => return Ok(None),
      },
      ExprKind::Var(v) => v,
      _ => return Ok(None),
    };

    if !v.definition {
      return Ok(None);
    }

    let index = ctx.varproc(self.varproc)?.get_var_original_index(v.index);
    if let Some(new_) = this_vars.get(&index).copied() {
      let old = v.var_version_pair();
      let allowed = match denylist.get(&old) {
        None => true,
        Some(deny) => *deny != new_,
      };
      if allowed {
        return Ok(Some((old, new_)));
      }
    }
    this_vars.to_mut().insert(index, v.var_version_pair());

    if let Some(l) = leaked {
      l.insert(index, v.var_version_pair());
    }
    Ok(None)
  }

  fn remap_var_stat(&mut self, ctx: &mut Ctx, stat: StatId, from: VarVersionPair, to: VarVersionPair) -> Result<bool> {
    let _g = depth::guard()?;
    if from == to {
      return Err(DecompError::illegal_state(format!("Trying to remap var version {} in statement {} to itself!", from, ctx.s(stat)?)));
    }
    let mut success = false;
    if ctx.s(stat)?.exprents.is_none() {
      for st in ctx.stats_of(stat)? {
        success |= self.remap_var_stat(ctx, st, from, to)?;
      }

      for exp in ctx.get_stat_exprents(stat)? {
        if self.remap_var_expr(ctx, Some(exp), from, to)? {
          success = true;
        }
      }
    } else {
      let mut remapped = false;
      let mut x = 0usize;
      while x < ctx.s(stat)?.exprents.as_ref().map(|l| l.len()).unwrap_or(0) {
        let exp = *ctx.s(stat)?.exprents.as_ref().and_then(|l| l.get(x)).ok_or_else(|| DecompError::index("expression"))?;
        if self.remap_var_expr(ctx, Some(exp), from, to)? {
          remapped = true;
          if let Some(v) = ctx.e(exp)?.as_var() {
            if !v.definition {
              if let Some(l) = ctx.sm(stat)?.exprents.as_mut() {
                l.remove(x);
              }
              continue;
            }
          }
        }
        x += 1;
      }
      success |= remapped;
    }

    if success {
      let defs = ctx.s(stat)?.var_definitions.clone();
      let mut keep = Vec::with_capacity(defs.len());
      for exp in defs {
        if let Some(v) = ctx.e(exp)?.as_var().cloned() {
          if from == v.var_version_pair() {
            continue;
          } else if to.var == v.index && to.version == v.version {
            if let Some(merged) = self.get_merged_type_pairs(ctx, from, to)? {
              if let Some(vm) = ctx.em(exp)?.as_var_mut() {
                vm.var_type = Some(merged);
              }
            }
          }
        }
        keep.push(exp);
      }
      ctx.sm(stat)?.var_definitions = keep;
    }
    Ok(success)
  }

  fn remap_var_expr(&mut self, ctx: &mut Ctx, exprent: Option<ExprId>, from: VarVersionPair, to: VarVersionPair) -> Result<bool> {
    // Sometimes there are null exprents?
    let exprent = match exprent {
      Some(e) => e,
      None => return Ok(false),
    };
    let lst = ops::get_all_exprents_self(ctx, exprent, true)?;

    let mut remapped = false;

    for expr in lst {
      match ctx.e(expr)?.kind.clone() {
        ExprKind::Assignment(ass) => {
          let left = match ctx.e(ass.left)?.as_var() {
            Some(v) => v.var_version_pair(),
            None => continue,
          };
          let right_type = match ctx.e(ass.right)?.as_const() {
            Some(c) => c.const_type.clone(),
            None => continue,
          };
          if left != from && left != to {
            continue;
          }

          if right_type.is_constant(&VARTYPE_NULL) {
            continue;
          }
          let merged = match self.get_merged_type_pairs(ctx, from, to)? {
            Some(m) => m,
            // Types incompatible, do not merge
            None => continue,
          };

          // Merged constant assignment, attempt to set the constant type to ensure that it's correct
          // We can only do this if the merged type is a superset of the old type
          if merged.higher_equal_in_lattice_than(&right_type) && can_const_type_merge(&merged) {
            if let Some(c) = ctx.em(ass.right)?.as_const_mut() {
              c.const_type = merged;
            }
          }
        }
        ExprKind::Var(v) => {
          if v.var_version_pair() != from {
            continue;
          }
          let merged = match self.get_merged_type_pairs(ctx, from, to)? {
            Some(m) => m,
            // Types incompatible, do not merge
            None => continue,
          };

          if let Some(vm) = ctx.em(expr)?.as_var_mut() {
            vm.index = to.var;
            vm.version = to.version;
            vm.var_type = Some(merged.clone());
            if vm.definition {
              vm.definition = false;
            }
          }
          ctx.varproc_mut(self.varproc)?.set_var_type(to, merged);
          remapped = true;
        }
        _ => {}
      }
    }
    Ok(remapped)
  }

  fn get_merged_type_pairs(&self, ctx: &Ctx, from: VarVersionPair, to: VarVersionPair) -> Result<Option<VarType>> {
    let tp = &ctx.varproc(self.varproc)?.var_versions.as_ref().ok_or_else(|| DecompError::null("var versions not processed"))?.type_processor;
    Ok(get_merged_type(
      tp.lower_bounds.get(&from),
      tp.lower_bounds.get(&to),
      tp.upper_bounds.get(&from),
      tp.upper_bounds.get(&to),
    ))
  }

  fn propagate_lvts(&mut self, ctx: &mut Ctx, stat: StatId) -> Result<()> {
    let md = MethodDescriptor::parse(&self.mt.descriptor)?;
    let mut types: IndexMap<VarVersionPair, VarInfo> = IndexMap::default();

    if ctx.varproc(self.varproc)?.has_lvt() {
      let mut index: i32 = 0;
      if !self.mt.has_modifier(ACC_STATIC) {
        // Some enums give incomplete lvts?
        if let Some(lvt) = ctx.varproc(self.varproc)?.get_candidates(index) {
          if let Some(l0) = lvt.into_iter().next() {
            let info = VarInfo::new(ctx, Some(l0), None)?;
            types.insert(VarVersionPair::new(index, 0), info);
          }
        }
        index += 1;
      }

      for p in md.params.iter() {
        // Some enums give incomplete lvts?
        if let Some(lvt) = ctx.varproc(self.varproc)?.get_candidates(index) {
          if let Some(l0) = lvt.into_iter().next() {
            let info = VarInfo::new(ctx, Some(l0), None)?;
            types.insert(VarVersionPair::new(index, 0), info);
          }
        }
        index += p.stack_size;
      }
    }

    find_types_stat(ctx, Some(stat), &mut types)?;

    let mut type_names: RenameInput = IndexMap::default();
    for (k, v) in &types {
      type_names.insert(*k, (v.var_type.clone(), v.cast.clone()));
    }

    let mt = self.mt.clone();
    let renames = ctx.rename_variables(&mt, &type_names)?;

    // Stuff the parent context into enclosed child methods
    let mut methods: Vec<Arc<StructMethod>> = Vec::new();
    let mut seen: HashSet<usize> = HashSet::new();
    let mut add_method = |m: Arc<StructMethod>, methods: &mut Vec<Arc<StructMethod>>| {
      if seen.insert(method_identity(&m)) {
        methods.push(m);
      }
    };
    let mut new_exprents: Vec<ExprId> = Vec::new();
    statement_iterate(ctx, Some(self.root), &mut |ctx, e| {
      if ctx.e(e)?.as_new().map(|n| n.anonymous).unwrap_or(false) {
        new_exprents.push(e);
      }
      Ok(())
    })?;
    for e in new_exprents {
      //TODO: Check for Lambda here?
      let n = ctx.e(e)?.as_new().cloned().ok_or_else(|| DecompError::class_cast("not a NewExprent"))?;
      let child = match ctx.class_node(n.new_type.val()) {
        Some(c) => c,
        None => continue,
      };
      let cnode = ctx.node(child)?.clone();
      if n.lambda {
        let li = cnode.lambda()?;
        if !li.is_method_reference {
          let m = cnode
            .class_struct
            .get_method(&li.content_method_name, &li.content_method_descriptor)
            .cloned()
            .ok_or_else(|| DecompError::null("lambda content method not found"))?;
          add_method(m, &mut methods);
        }
      } else {
        for m in cnode.class_struct.get_methods().iter() {
          add_method(m.clone(), &mut methods);
        }
      }
    }

    // Local classes aren't added into the method body yet
    let this_key = make_unique_key(&self.mt.name, &self.mt.descriptor);
    let owner = ctx.class_node(&self.mt.class_qualified_name).ok_or_else(|| DecompError::null("class node of the method not found"))?;
    for nested in ctx.node(owner)?.nested.clone() {
      let nn = ctx.node(nested)?;
      if nn.type_ == NodeType::Local && nn.enclosing_method.as_deref() == Some(this_key.as_str()) {
        for m in nn.class_struct.get_methods().iter() {
          add_method(m.clone(), &mut methods);
        }
      }
    }

    for meth in &methods {
      ctx.add_namer_parent_context(meth, &mt)?;
    }

    let mut lvts: HashMap<VarVersionPair, LocalVariable> = HashMap::new();

    let is_static = self.mt.has_modifier(ACC_STATIC);
    for (idx, info) in types {
      // skip this. we can't rename it
      if idx.var == 0 && !is_static {
        continue;
      }
      let rename = renames.as_ref().and_then(|r| r.get(&idx)).cloned();

      if let Some(r) = &rename {
        set_var_name(ctx, self.varproc, idx, r)?;
      }

      if let Some(mut lvt) = info.lvt {
        if let Some(r) = &rename {
          lvt = lvt.rename(r);
        }
        ctx.varproc_mut(self.varproc)?.set_var_lvt(idx, lvt.clone());
        lvts.insert(idx, lvt);
      }
    }

    apply_types_stat(ctx, Some(stat), &lvts)
  }

  // =========== Iterative Variable Renaming ===========
  // This is the variable renamer, in charge of remapping variables in the case of clashing with other variables with the same name.
  // The algorithm roughly is as follows:
  // 1)   Pick the next statement to iterate to (start at root)
  // 2)   Iterate through all the expressions in the statement, making note of any that have variable definitions.
  // 2.1) For each variable definition, find its name.
  // 2.2) If the name has already been defined, pick a new name. If it has not been, record that name as already used.
  // 3)   Recurse on any child statements, with the context of the variable definitions that the current statement has.
  // 4)   At the end, remove all the names that we've recorded from the current statement. The variables will have fallen out of scope,
  //      and such don't need renaming if encountered later.
  //
  // 1.1) The context must start with the method parameters defined. They will never go out of scope.
  // 1.2) Ensure that all of the 'variable definitions' of the statement are also properly iterated.
  // 2.3) If a lambda is seen, recurse on the lambda body with the current context, making sure to mark parameters.
  // 2.4) If the current statement is in a switch, try to see if we can get away with scoping the switch.
  // 3.1) Recursion on if statements is incredibly tricky. We need to take extra care to ensure that the head statement iterates *first*
  //      and that the else branch has a context clear of the if branch.
  pub fn remap_clashing_names(&mut self, ctx: &mut Ctx, root: StatId, mt: &Arc<StructMethod>) -> Result<()> {
    let mut st = ClashState::default();

    // Put all of the parameters into the name map
    let md = MethodDescriptor::parse(&mt.descriptor)?;
    let mut start: i32 = if mt.has_modifier(ACC_STATIC) { 0 } else { 1 };
    for (i, p) in md.params.iter().enumerate() {
      let vvp = VarVersionPair::new(i as i32 + start, 0);
      let vim = VarInMethod { pair: vvp, mt: method_identity(mt) };
      st.live_var_defs.insert(vim.clone());
      if let Some(name) = ctx.varproc(self.varproc)?.get_var_name(vvp).cloned() {
        st.name_map.insert(vim, name);
      } else {
        st.name_map.remove(&vim);
      }

      start += p.stack_size - 1;
    }

    st.seen_methods.insert(make_unique_key(&mt.name, &mt.descriptor));

    let mut cur = HashSet::new();
    self.iterate_clashing_names(ctx, root, mt, &mut st, &mut cur)
  }
}

/// A statement together with the arena it lives in (the owner of the arena): the clashing name
/// analysis follows anonymous classes and lambdas into other top-level classes, and statement ids
/// are unique per arena only.
type StatKey = (Option<NodeId>, StatId);

/// The key of the `null` parent of a root statement: one key for all methods, like in Java.
const NULL_STAT: StatId = StatId(u32::MAX);

/// `varDefinitions` key of the parent `parent` of a statement of the active arena.
fn parent_key(ctx: &Ctx, parent: Option<StatId>) -> StatKey {
  match parent {
    Some(p) => (ctx.arena_owner, p),
    None => (None, NULL_STAT),
  }
}

/// Mutable state shared by the clashing name iteration.
#[derive(Default)]
struct ClashState {
  var_definitions: HashMap<StatKey, HashSet<VarInMethod>>,
  live_var_defs: HashSet<VarInMethod>,
  name_map: HashMap<VarInMethod, String>,
  seen_methods: HashSet<String>,
}

fn var_exprent_to_string(ctx: &Ctx, e: ExprId) -> Result<String> {
  let v = ctx.e(e)?.as_var().ok_or_else(|| DecompError::class_cast("not a VarExprent"))?;
  Ok(format!("VarExprent[{},{}{}]", v.index, v.version, if v.definition { " Def" } else { "" }))
}

fn find_all_var_exprents(ctx: &Ctx, stat: StatId, lookup: &mut HashMap<VarVersionPair, VarId>) -> Result<()> {
  let _g = depth::guard()?;
  for exprent in &ctx.s(stat)?.var_definitions {
    if let Some(v) = ctx.e(*exprent)?.as_var() {
      lookup.insert(v.var_version_pair(), *exprent);
    }
  }
  if let Some(lst) = &ctx.s(stat)?.exprents {
    for exprent in lst {
      for exp in ops::get_all_exprents_self(ctx, *exprent, true)? {
        if let Some(v) = ctx.e(exp)?.as_var() {
          lookup.insert(v.var_version_pair(), exp);
        }
      }
    }
  }

  for sub in ctx.stats_of(stat)? {
    find_all_var_exprents(ctx, sub, lookup)?;
  }
  Ok(())
}

/// `getAllVars(lst)`
fn get_all_vars(ctx: &Ctx, lst: &[ExprId]) -> Result<Vec<ExprId>> {
  let mut list_temp = Vec::new();
  for expr in lst {
    list_temp.extend(ops::get_all_exprents_rec(ctx, *expr, true)?);
    list_temp.push(*expr);
  }
  let mut res = Vec::new();
  for e in list_temp {
    if ctx.e(e)?.is_var() {
      res.push(e);
    }
  }
  Ok(res)
}

fn set_definition(ctx: &mut Ctx, expr: ExprId, index: i32) -> Result<bool> {
  if let Some(a) = ctx.e(expr)?.as_assignment() {
    let left = a.left;
    if ctx.e(left)?.as_var().map(|v| v.index) == Some(index) {
      if let Some(v) = ctx.em(left)?.as_var_mut() {
        v.definition = true;
      }
      return Ok(true);
    }
  }
  Ok(false)
}

fn find_lvt_stat(ctx: &Ctx, index: i32, stat: StatId) -> Result<Option<LocalVariable>> {
  let _g = depth::guard()?;
  match &ctx.s(stat)?.exprents {
    None => {
      for st in ctx.stats_of(stat)? {
        if let Some(l) = find_lvt_stat(ctx, index, st)? {
          return Ok(Some(l));
        }
      }
      for exp in ctx.get_stat_exprents(stat)? {
        if let Some(l) = find_lvt_expr(ctx, index, exp)? {
          return Ok(Some(l));
        }
      }
    }
    Some(exprs) => {
      for exp in exprs {
        if let Some(l) = find_lvt_expr(ctx, index, *exp)? {
          return Ok(Some(l));
        }
      }
    }
  }
  Ok(None)
}

fn find_lvt_expr(ctx: &Ctx, index: i32, exp: ExprId) -> Result<Option<LocalVariable>> {
  let _g = depth::guard()?;
  for e in ops::get_all_exprents(ctx, exp)? {
    if let Some(l) = find_lvt_expr(ctx, index, e)? {
      return Ok(Some(l));
    }
  }
  Ok(match ctx.e(exp)?.as_var() {
    Some(v) if v.index == index => v.lvt.as_deref().cloned(),
    _ => None,
  })
}

fn identify_parent(ctx: &Ctx, stat: StatId) -> Result<StatId> {
  let parent = ctx.s(stat)?.parent.ok_or_else(|| DecompError::null("statement without parent"))?;
  let pt = ctx.s(parent)?.type_;
  if (pt == StatementType::If || pt == StatementType::Switch) && ctx.get_basichead(parent)? == stat {
    return ctx.s(parent)?.parent.ok_or_else(|| DecompError::null("statement without parent"));
  }
  // TODO: do ?
  Ok(parent)
}

fn is_var_read_remote(ctx: &Ctx, stat: StatId, v: VarVersionPair, check_assign: bool, filter: &[StatId]) -> Result<bool> {
  let _g = depth::guard()?;
  for st in ctx.stats_of(stat)? {
    if is_var_read_remote(ctx, st, v, check_assign, filter)? {
      return Ok(true);
    }
  }

  if filter.contains(&stat) {
    return Ok(false);
  }

  if ctx.s(stat)?.type_ == StatementType::BasicBlock {
    let exprs = ctx.s(stat)?.exprents.clone().ok_or_else(|| DecompError::null("basic block without expressions"))?;
    if check_assign {
      for ex in exprs {
        for e in ops::get_all_exprents_self(ctx, ex, true)? {
          match &ctx.e(e)?.kind {
            ExprKind::Assignment(a) => {
              if ctx.e(a.left)?.as_var().map(|x| x.index) == Some(v.var) {
                return Ok(true);
              }
            }
            ExprKind::Function(f) if f.func_type.is_ppmm() => {
              let op0 = f.operand(0)?;
              if ctx.e(op0)?.as_var().map(|x| x.index) == Some(v.var) {
                return Ok(true);
              }
            }
            _ => {}
          }
        }
      }
    } else {
      for ex in exprs {
        if ops::contains_var(ctx, ex, v)? {
          return Ok(true);
        }
      }
    }
  }
  Ok(false)
}

fn can_const_type_merge(t: &VarType) -> bool {
  if t.type_family == TypeFamily::Object {
    return t.is_constant(&VARTYPE_STRING) || t.is_constant(&VARTYPE_CLASS) || t.is_constant(&VARTYPE_NULL);
  }
  true
}

fn get_merged_type(from_min: Option<&VarType>, to_min: Option<&VarType>, from_max: Option<&VarType>, to_max: Option<&VarType>) -> Option<VarType> {
  if let (Some(fm), Some(tm)) = (from_min, to_min) {
    if fm == tm {
      // Short circuit this for simplicities sake
      return Some(fm.clone());
    }
  }
  let t = match (from_min, to_min) {
    (None, t) => t.cloned(),
    (f, None) => f.cloned(),
    (Some(f), Some(t)) => VarType::join(f, t),
  };
  let (t, from_min, to_min) = match (t, from_min, to_min) {
    // no common supertype, skip the remapping
    (Some(t), Some(f), Some(tm)) => (t, f, tm),
    _ => return None,
  };
  if t.type_ == CodeType::Object {
    match to_max {
      // The target var is used in direct invocations
      Some(tmax) => match from_max {
        // Max types are the highest class that this variable is used as a direct instance of without any casts.
        // This will pull up the to var type if the from requires a higher class type.
        // EXA: Collection -> List
        Some(fmax) => {
          if instance_of(fmax.val(), tmax.val()) {
            return Some(fmax.clone());
          }
        }
        // Pull to up to from: List -> ArrayList
        None => {
          if instance_of(from_min.val(), tmax.val()) {
            return Some(from_min.clone());
          }
        }
      },
      None => match from_max {
        Some(fmax) => {
          if instance_of(fmax.val(), to_min.val()) {
            return Some(fmax.clone());
          }
        }
        None => {
          if instance_of(to_min.val(), from_min.val()) {
            return Some(to_min.clone());
          }
          if instance_of(from_min.val(), to_min.val()) {
            return Some(to_min.clone());
          }
        }
      },
    }
    None
  } else {
    // Both nonnull at this point
    if !from_min.higher_in_lattice_than(to_min) {
      // If type we're merging into the old type isn't a strict superset of the old type, we cannot merge
      return None;
    }
    Some(t)
  }
}

/// `VarInfo`
struct VarInfo {
  lvt: Option<LocalVariable>,
  cast: String,
  var_type: Option<VarType>,
}

impl VarInfo {
  fn new(ctx: &mut Ctx, lvt: Option<LocalVariable>, var_type: Option<VarType>) -> Result<Self> {
    let cast = match (&lvt, &var_type) {
      (Some(l), _) if l.signature.is_some() => {
        let sig = l.signature.clone().unwrap_or_default();
        let t = vt::parse(&sig)?;
        type_names::get_cast_type_name(ctx, &t, false)?
      }
      (Some(l), _) => {
        let t = l.get_var_type()?;
        type_names::get_cast_type_name(ctx, &t, false)?
      }
      (None, Some(t)) => type_names::get_cast_type_name(ctx, t, false)?,
      (None, None) => "this".to_string(),
    };
    Ok(VarInfo { lvt, cast, var_type })
  }
}

fn find_types_stat(ctx: &mut Ctx, stat: Option<StatId>, types: &mut IndexMap<VarVersionPair, VarInfo>) -> Result<()> {
  let _g = depth::guard()?;
  let stat = match stat {
    Some(s) => s,
    None => return Ok(()),
  };

  for exp in ctx.s(stat)?.var_definitions.clone() {
    find_types_expr(ctx, exp, types)?;
  }

  match ctx.s(stat)?.exprents.clone() {
    None => {
      for st in ctx.stats_of(stat)? {
        find_types_stat(ctx, Some(st), types)?;
      }
      for exp in ctx.get_stat_exprents(stat)? {
        find_types_expr(ctx, exp, types)?;
      }
    }
    Some(exprs) => {
      for exp in exprs {
        find_types_expr(ctx, exp, types)?;
      }
    }
  }
  Ok(())
}

fn find_types_expr(ctx: &mut Ctx, exp: ExprId, types: &mut IndexMap<VarVersionPair, VarInfo>) -> Result<()> {
  for exprent in ops::get_all_exprents_self(ctx, exp, true)? {
    let v = match ctx.e(exprent)?.as_var() {
      Some(v) => v.clone(),
      None => continue,
    };
    let ver = v.var_version_pair();
    let vtype = var::get_var_type(ctx, exprent)?;
    if v.definition {
      let info = VarInfo::new(ctx, v.lvt.as_deref().cloned(), Some(vtype))?;
      types.insert(ver, info);
    } else {
      // LinkedHashMap.put keeps the position of existing keys (IndexMap::insert does the same)
      let info = match types.get(&ver) {
        None => VarInfo::new(ctx, v.lvt.as_deref().cloned(), Some(vtype))?,
        Some(e) if e.lvt.is_none() && v.lvt.is_some() => {
          let t = e.var_type.clone();
          VarInfo::new(ctx, v.lvt.as_deref().cloned(), t)?
        }
        Some(_) => continue,
      };
      types.insert(ver, info);
    }
  }
  Ok(())
}

fn apply_types_stat(ctx: &mut Ctx, stat: Option<StatId>, types: &HashMap<VarVersionPair, LocalVariable>) -> Result<()> {
  let _g = depth::guard()?;
  let stat = match stat {
    Some(s) if !types.is_empty() => s,
    _ => return Ok(()),
  };

  for exp in ctx.s(stat)?.var_definitions.clone() {
    apply_types_expr(ctx, Some(exp), types)?;
  }

  match ctx.s(stat)?.exprents.clone() {
    None => {
      for st in ctx.stats_of(stat)? {
        apply_types_stat(ctx, Some(st), types)?;
      }
      for exp in ctx.get_stat_exprents(stat)? {
        apply_types_expr(ctx, Some(exp), types)?;
      }
    }
    Some(exprs) => {
      for exp in exprs {
        apply_types_expr(ctx, Some(exp), types)?;
      }
    }
  }
  Ok(())
}

fn apply_types_expr(ctx: &mut Ctx, exprent: Option<ExprId>, types: &HashMap<VarVersionPair, LocalVariable>) -> Result<()> {
  let exprent = match exprent {
    Some(e) => e,
    None => return Ok(()),
  };
  for expr in ops::get_all_exprents_self(ctx, exprent, true)? {
    let pair = match ctx.e(expr)?.as_var() {
      Some(v) => v.var_version_pair(),
      None => continue,
    };
    if let Some(lvt) = types.get(&pair) {
      var::set_lvt(ctx, expr, Some(lvt.clone()))?;
    }
  }
  Ok(())
}

/// `isVarReadFirst(var, stat, index, allowlist...)`
fn is_var_read_first_stat(ctx: &Ctx, v: VarVersionPair, stat: StatId, index: usize, allowlist: &[ExprId]) -> Result<bool> {
  let _g = depth::guard()?;
  match &ctx.s(stat)?.exprents {
    None => {
      let objs = sequential_objects(ctx, stat)?;
      for obj in objs.iter().skip(index) {
        let read = match obj {
          SeqObj::Stat(s) => is_var_read_first_stat(ctx, v, *s, 0, allowlist)?,
          SeqObj::Expr(e) => is_var_read_first_expr(ctx, v, *e, allowlist)?,
        };
        if read {
          return Ok(true);
        }
      }
    }
    Some(exprs) => {
      for e in exprs.iter().skip(index) {
        if is_var_read_first_expr(ctx, v, *e, allowlist)? {
          return Ok(true);
        }
      }
    }
  }
  Ok(false)
}

fn is_var_read_first_expr(ctx: &Ctx, target: VarVersionPair, exp: ExprId, allowlist: &[ExprId]) -> Result<bool> {
  let assign_left = ctx.e(exp)?.as_assignment().map(|a| a.left);
  let func_op0 = match ctx.e(exp)?.as_function() {
    Some(f) if f.func_type.is_ppmm() => Some(f.operand(0)?),
    _ => None,
  };

  for ex in ops::get_all_exprents_self(ctx, exp, true)? {
    if let Some(v) = ctx.e(ex)?.as_var() {
      if v.index == target.var && v.version == target.version {
        let allowed = assign_left == Some(ex) || func_op0 == Some(ex) || allowlist.contains(&ex);
        if !allowed {
          return Ok(true);
        }
      }
    }
  }
  Ok(false)
}

fn set_non_final(ctx: &mut Ctx, stat: StatId, un_initialized: &mut HashSet<VarVersionPair>) -> Result<()> {
  let _g = depth::guard()?;
  if let Some(exprs) = ctx.s(stat)?.exprents.clone() {
    for exp in exprs {
      if let Some(v) = ctx.e(exp)?.as_var() {
        un_initialized.insert(v.var_version_pair());
      } else {
        set_non_final_expr(ctx, Some(exp), un_initialized)?;
      }
    }
  }

  let defs = ctx.s(stat)?.var_definitions.clone();
  if !defs.is_empty() && ctx.s(stat)?.type_ == StatementType::Do {
    for v in defs {
      un_initialized.insert(pair_of(ctx, v)?);
    }
  }

  match ctx.s(stat)?.kind.clone() {
    StatKind::Do(d) => {
      set_non_final_expr(ctx, d.init, un_initialized)?;
      set_non_final_expr(ctx, d.inc, un_initialized)?;
    }
    StatKind::If(d) => {
      if let (Some(ifstat), Some(elsestat)) = (d.ifstat, d.elsestat) {
        let first = ctx.first(stat)?;
        set_non_final(ctx, first, un_initialized)?;
        let mut copy = un_initialized.clone();
        set_non_final(ctx, ifstat, &mut copy)?;
        set_non_final(ctx, elsestat, un_initialized)?;
        return Ok(());
      }
    }
    _ => {}
  }

  for st in ctx.stats_of(stat)? {
    set_non_final(ctx, st, un_initialized)?;
  }
  Ok(())
}

fn set_non_final_expr(ctx: &mut Ctx, exp: Option<ExprId>, un_initialized: &mut HashSet<VarVersionPair>) -> Result<()> {
  let _g = depth::guard()?;
  let exp = match exp {
    Some(e) => e,
    None => return Ok(()),
  };

  let v = match &ctx.e(exp)?.kind {
    ExprKind::Assignment(a) => ctx.e(a.left)?.as_var().map(|_| a.left),
    ExprKind::Function(f) if f.func_type.is_ppmm() => {
      let op0 = f.operand(0)?;
      ctx.e(op0)?.as_var().map(|_| op0)
    }
    _ => None,
  };

  if let Some(v) = v {
    let ve = ctx.e(v)?.as_var().cloned().ok_or_else(|| DecompError::class_cast("not a VarExprent"))?;
    if !ve.definition && !un_initialized.remove(&ve.var_version_pair()) {
      let vp = ve.processor.ok_or_else(|| DecompError::null("variable without processor"))?;
      ctx.varproc_mut(vp)?.set_var_final(ve.var_version_pair(), FinalType::NonFinal);
    }
  }

  for ex in ops::get_all_exprents(ctx, exp)? {
    set_non_final_expr(ctx, Some(ex), un_initialized)?;
  }
  Ok(())
}

/// `StatementIterator.iterate(stat, itr)`
fn statement_iterate(ctx: &mut Ctx, stat: Option<StatId>, itr: &mut dyn FnMut(&mut Ctx, ExprId) -> Result<()>) -> Result<()> {
  let _g = depth::guard()?;
  let stat = match stat {
    Some(s) => s,
    None => return Ok(()),
  };

  for exp in ctx.s(stat)?.var_definitions.clone() {
    statement_iterate_expr(ctx, exp, itr)?;
  }

  match ctx.s(stat)?.exprents.clone() {
    None => {
      for st in ctx.stats_of(stat)? {
        statement_iterate(ctx, Some(st), itr)?;
      }
      for expr in ctx.get_stat_exprents(stat)? {
        statement_iterate_expr(ctx, expr, itr)?;
      }
    }
    Some(exprs) => {
      for exp in exprs {
        statement_iterate_expr(ctx, exp, itr)?;
      }
    }
  }
  Ok(())
}

fn statement_iterate_expr(ctx: &mut Ctx, exp: ExprId, itr: &mut dyn FnMut(&mut Ctx, ExprId) -> Result<()>) -> Result<()> {
  for exprent in ops::get_all_exprents_self(ctx, exp, true)? {
    itr(ctx, exprent)?;
  }
  Ok(())
}

impl VarDefinitionHelper {
  fn iterate_clashing_names(
    &mut self,
    ctx: &mut Ctx,
    stat: StatId,
    mt: &Arc<StructMethod>,
    st: &mut ClashState,
    cur_var_defs: &mut HashSet<VarInMethod>,
  ) -> Result<()> {
    let _g = depth::guard()?;
    let mut should_remove_at_end = false;
    let stat_parent = ctx.s(stat)?.parent;

    // Process var definitions as owned by the parent- they come before the statement, and so their scope extends past the actual statement.
    for exprent in ctx.s(stat)?.var_definitions.clone() {
      let mut up_defs = HashSet::new();
      self.iterate_clashing_exprent(ctx, stat, mt, st, Some(exprent), &mut up_defs, &mut HashSet::new(), &mut HashSet::new())?;
      st.live_var_defs.extend(up_defs.iter().cloned());
      st.defs_of(parent_key(ctx, stat_parent)).extend(up_defs);
    }

    // Process head of if first. The head comes *before* the actual if() expression, and so it must be owned by the if's parent.
    let stype = ctx.s(stat)?.type_;
    if stype == StatementType::If {
      let mut up_defs = HashSet::new();
      let basic = ctx.get_basichead(stat)?;
      for exprent in ctx.s(basic)?.exprents.clone().ok_or_else(|| DecompError::null("basic block without expressions"))? {
        self.iterate_clashing_exprent(ctx, basic, mt, st, Some(exprent), &mut up_defs, &mut HashSet::new(), &mut HashSet::new())?;
      }

      st.live_var_defs.extend(up_defs.iter().cloned());
      st.defs_of(parent_key(ctx, stat_parent)).extend(up_defs);
    }

    // If this is a basic block, iterate all exprents
    let mut statement_vars: HashMap<StatId, HashSet<VarInMethod>> = HashMap::new();
    let mut post: HashSet<VarInMethod> = HashSet::new();
    if let Some(exprents) = ctx.s(stat)?.exprents.clone() {
      for exprent in exprents {
        // Sort order here is crucial!
        // Say, for example, "MyType t = method(t -> ....);"
        // It is imperative that the lhs of the assign comes first, so that any defs in the rhs can be properly seen.
        self.iterate_clashing_exprent(ctx, stat, mt, st, Some(exprent), cur_var_defs, &mut HashSet::new(), &mut HashSet::new())?;
      }
    } else {
      match ctx.s(stat)?.kind.clone() {
        StatKind::TryCatch(d) => {
          // Resources and catch vars are only in context in certain statements
          let stats = ctx.stats_of(stat)?;
          for (i, sub) in stats.iter().enumerate() {
            let mut st_vars = HashSet::new();
            if i == 0 {
              // Process var definitions in resources
              for exp in &d.resources {
                self.iterate_clashing_exprent(ctx, *sub, mt, st, Some(*exp), &mut st_vars, &mut HashSet::new(), &mut HashSet::new())?;
              }
            } else {
              // Process var definitions in catch
              let exp = *d.vars.get(i - 1).ok_or_else(|| DecompError::index("catch variable index"))?;
              self.iterate_clashing_exprent(ctx, *sub, mt, st, Some(exp), &mut st_vars, &mut HashSet::new(), &mut HashSet::new())?;
            }
            for v in &st_vars {
              st.live_var_defs.remove(v);
            }
            statement_vars.insert(*sub, st_vars);
          }
        }
        StatKind::Switch(d) => {
          // Variables defined in case values and case guards are only in context in their respective statements
          self.iterate_clashing_exprent(ctx, stat, mt, st, d.head, cur_var_defs, &mut HashSet::new(), &mut HashSet::new())?;
          for (i, sub) in d.case_statements.iter().enumerate() {
            let mut st_vars = HashSet::new();
            // Process var definitions in case values
            for exp in d.case_values.get(i).cloned().unwrap_or_default().into_iter().flatten() {
              self.iterate_clashing_exprent(ctx, *sub, mt, st, Some(exp), &mut st_vars, &mut HashSet::new(), &mut HashSet::new())?;
            }
            // Process var definitions in case guard
            if let Some(Some(exp)) = d.case_guards.get(i) {
              self.iterate_clashing_exprent(ctx, *sub, mt, st, Some(*exp), &mut st_vars, &mut HashSet::new(), &mut HashSet::new())?;
            }
            for v in &st_vars {
              st.live_var_defs.remove(v);
            }
            statement_vars.insert(*sub, st_vars);
          }
        }
        StatKind::If(d) => {
          let mut when_true = HashSet::new();
          let mut when_false = HashSet::new();
          let head = d.head.ok_or_else(|| DecompError::null("if statement without head"))?;
          let cond = crate::modules::decompiler::exps::if_::condition(ctx, head)?;
          self.iterate_clashing_exprent(ctx, stat, mt, st, Some(cond), cur_var_defs, &mut when_true, &mut when_false)?;
          let if_complete_normally = match d.ifstat {
            None => true,
            Some(s) => !ctx.get_successor_edges(s, TYPE_REGULAR)?.is_empty(),
          };
          let else_complete_normally = match d.elsestat {
            None => true,
            Some(s) => !ctx.get_successor_edges(s, TYPE_REGULAR)?.is_empty(),
          };
          if !if_complete_normally && else_complete_normally {
            post = when_false.clone();
          } else if if_complete_normally && !else_complete_normally {
            post = when_true.clone();
          }
          if let Some(s) = d.ifstat {
            statement_vars.insert(s, when_true);
          }
          if let Some(s) = d.elsestat {
            statement_vars.insert(s, when_false);
          }
        }
        StatKind::Do(d) => {
          let mut when_true = HashSet::new();
          let mut when_false = HashSet::new();
          if let Some(init) = d.init {
            self.iterate_clashing_exprent(ctx, stat, mt, st, Some(init), cur_var_defs, &mut HashSet::new(), &mut HashSet::new())?;
          }
          if let Some(cond) = d.condition {
            self.iterate_clashing_exprent(ctx, stat, mt, st, Some(cond), cur_var_defs, &mut when_true, &mut when_false)?;
          }
          if let Some(inc) = d.inc {
            st.live_var_defs.extend(when_true.iter().cloned());
            self.iterate_clashing_exprent(ctx, stat, mt, st, Some(inc), cur_var_defs, &mut HashSet::new(), &mut HashSet::new())?;
            for v in &when_true {
              st.live_var_defs.remove(v);
            }
          }

          if ctx.get_successor_edges(stat, crate::modules::decompiler::stat_edge::TYPE_BREAK)?.is_empty() {
            post = when_false.clone();
          }
          if d.looptype == DoType::While || d.looptype == DoType::For {
            let first = ctx.first(stat)?;
            statement_vars.insert(first, when_true);
          }
        }
        _ => {
          // Process var definitions in statement head
          for exp in ctx.get_stat_exprents(stat)? {
            self.iterate_clashing_exprent(ctx, stat, mt, st, Some(exp), cur_var_defs, &mut HashSet::new(), &mut HashSet::new())?;
          }
        }
      }

      should_remove_at_end = true;
    }

    st.live_var_defs.extend(cur_var_defs.iter().cloned());
    st.var_definitions.insert((ctx.arena_owner, stat), cur_var_defs.clone());

    // Phantom switch statements don't need variable remapping as switch expressions have isolated branches
    let iterate = !(stype == StatementType::Switch && ctx.s(stat)?.phantom);

    let seperate = stype == StatementType::If || stype == StatementType::TryCatch;
    if iterate {
      let basichead = if stype == StatementType::If { Some(ctx.get_basichead(stat)?) } else { None };
      for sub in ctx.stats_of(stat)? {
        // We've already looked at the head- don't look again!
        if basichead == Some(sub) {
          continue;
        }
        let mut st_vars = HashSet::new();
        let tmp_vars = statement_vars.get(&sub).cloned().unwrap_or_default();
        st.live_var_defs.extend(tmp_vars.iter().cloned());
        self.iterate_clashing_names(ctx, sub, mt, st, &mut st_vars)?;
        for v in &tmp_vars {
          st.live_var_defs.remove(v);
        }
        if seperate {
          st.clear_statement((ctx.arena_owner, sub));
          st.clear_statement((ctx.arena_owner, stat));
        }
      }
    }

    if should_remove_at_end {
      st.clear_statement((ctx.arena_owner, stat));
    }

    let keys: Vec<StatKey> = st.var_definitions.keys().copied().collect();
    for (arena, k) in keys {
      if k == NULL_STAT {
        // Java: `st.getParent()` on the `null` key
        return Err(DecompError::null("parent of a root statement"));
      }
      // statements of other arenas belong to other methods, their parent is never `stat`
      if arena == ctx.arena_owner && ctx.s(k)?.parent == Some(stat) {
        st.clear_statement((arena, k));
      }
    }

    if stype != StatementType::Root {
      st.defs_of(parent_key(ctx, stat_parent)).extend(post.iter().cloned());
      st.live_var_defs.extend(post);
    }
    Ok(())
  }

  #[allow(clippy::too_many_arguments)]
  fn iterate_clashing_exprent(
    &mut self,
    ctx: &mut Ctx,
    stat: StatId,
    mt: &Arc<StructMethod>,
    st: &mut ClashState,
    exprent: Option<ExprId>,
    cur_var_defs: &mut HashSet<VarInMethod>,
    when_true: &mut HashSet<VarInMethod>,
    when_false: &mut HashSet<VarInMethod>,
  ) -> Result<()> {
    let _g = depth::guard()?;
    let exprent = exprent.ok_or_else(|| DecompError::null("null expression"))?;
    let mut iterate = true;

    if let Some(new_exprent) = ctx.e(exprent)?.as_new().cloned() {
      // Check if this is a lambda with a body
      if new_exprent.lambda && !new_exprent.method_reference {
        self.clashing_lambda(ctx, mt, st, &new_exprent)?;
      } else if !new_exprent.lambda && new_exprent.anonymous {
        self.clashing_anonymous(ctx, st, &new_exprent)?;
      }
    }

    if let Some(v) = ctx.e(exprent)?.as_var().cloned() {
      if v.definition {
        let pair = v.var_version_pair();
        let def = VarInMethod { pair, mt: method_identity(mt) };
        cur_var_defs.insert(def.clone());
        st.live_var_defs.insert(def);

        // Only process vars that have lvt as the default var<index>_<version> names can never conflict
        let vp_name = ctx.varproc(self.varproc)?.get_var_name(pair).cloned();
        if v.lvt.is_some() || vp_name.is_some() {
          let original_name = match &v.lvt {
            None => vp_name.clone().ok_or_else(|| DecompError::null("variable without name"))?,
            Some(l) => l.name.to_string(),
          };
          let name = st.rename(&original_name);

          let mut scoped_switch = false;
          if original_name != name {
            // Try to scope switch statements if possible as it's a less destructive operation when considering local variable names
            if let Some(parent) = direct_parent(ctx, stat)? {
              if ctx.s(parent)?.type_ == StatementType::Switch {
                // Find vars with the same name
                let same_var_name: Vec<VarInMethod> =
                  st.name_map.iter().filter(|(_, n)| **n == original_name).map(|(k, _)| k.clone()).collect();

                // Iterate through all cases
                let cases = ctx.s(parent)?.as_switch().map(|d| d.case_statements.clone()).unwrap_or_default();
                for case in cases {
                  // Check if the case branch has var defs
                  let case_var_defs = match st.var_definitions.get(&(ctx.arena_owner, case)) {
                    Some(c) => c.clone(),
                    None => continue,
                  };
                  for p in &same_var_name {
                    // Try to find var defs
                    if case_var_defs.contains(p) {
                      switch_stat::scope_case_statement(ctx, parent, case)?;
                      // Try to find the case statement that the current statement belongs to
                      if let Some(found_case) = find_case_owning(ctx, stat, parent)? {
                        // If found, scope the current statement
                        switch_stat::scope_case_statement(ctx, parent, found_case)?;
                      }

                      // scoped switch, don't remap
                      scoped_switch = true;
                    }
                  }
                }
              }
            }

            if !scoped_switch {
              // Remapped name
              self.clashing_names.insert(pair, name.clone());
            }
          }

          // Record the changed name if we didn't scope switch
          let value = if scoped_switch { original_name } else { name };
          st.name_map.insert(VarInMethod { pair, mt: method_identity(mt) }, value);
        }
      }
    }

    if let Some(function) = ctx.e(exprent)?.as_function().cloned() {
      iterate = false;
      // https://docs.oracle.com/javase/specs/jls/se25/html/jls-6.html#jls-6.3.1
      use crate::modules::decompiler::exps::FunctionType as F;
      match function.func_type {
        F::BooleanAnd => {
          for exp in &function.lst_operands {
            st.live_var_defs.extend(when_true.iter().cloned());
            self.iterate_clashing_exprent(ctx, stat, mt, st, Some(*exp), cur_var_defs, when_true, &mut HashSet::new())?;
          }
          for v in when_true.iter() {
            st.live_var_defs.remove(v);
          }
        }
        F::BooleanOr => {
          for exp in &function.lst_operands {
            st.live_var_defs.extend(when_false.iter().cloned());
            self.iterate_clashing_exprent(ctx, stat, mt, st, Some(*exp), cur_var_defs, &mut HashSet::new(), when_false)?;
          }
          for v in when_false.iter() {
            st.live_var_defs.remove(v);
          }
        }
        F::BoolNot => {
          self.iterate_clashing_exprent(ctx, stat, mt, st, Some(function.operand(0)?), cur_var_defs, when_false, when_true)?;
        }
        F::Ternary => {
          let mut sub_when_true = HashSet::new();
          let mut sub_when_false = HashSet::new();
          self.iterate_clashing_exprent(ctx, stat, mt, st, Some(function.operand(0)?), cur_var_defs, &mut sub_when_true, &mut sub_when_false)?;
          st.live_var_defs.extend(sub_when_true.iter().cloned());
          self.iterate_clashing_exprent(ctx, stat, mt, st, Some(function.operand(1)?), cur_var_defs, &mut HashSet::new(), &mut HashSet::new())?;
          for v in &sub_when_true {
            st.live_var_defs.remove(v);
          }
          st.live_var_defs.extend(sub_when_false.iter().cloned());
          self.iterate_clashing_exprent(ctx, stat, mt, st, Some(function.operand(2)?), cur_var_defs, &mut HashSet::new(), &mut HashSet::new())?;
          for v in &sub_when_false {
            st.live_var_defs.remove(v);
          }
        }
        F::Instanceof => {
          if function.lst_operands.len() > 2 {
            self.iterate_clashing_exprent(ctx, stat, mt, st, Some(function.operand(0)?), cur_var_defs, &mut HashSet::new(), &mut HashSet::new())?;
            self.iterate_clashing_exprent(ctx, stat, mt, st, Some(function.operand(2)?), when_true, &mut HashSet::new(), &mut HashSet::new())?;
            for v in when_true.iter() {
              st.live_var_defs.remove(v);
            }
          } else {
            iterate = true;
          }
        }
        _ => iterate = true,
      }
    }

    if iterate {
      for exp in ops::get_all_exprents(ctx, exprent)? {
        self.iterate_clashing_exprent(ctx, stat, mt, st, Some(exp), cur_var_defs, &mut HashSet::new(), &mut HashSet::new())?;
      }
    }
    Ok(())
  }

  /// Lambda bodies are renamed with the context of the outer method.
  fn clashing_lambda(&mut self, ctx: &mut Ctx, _mt: &Arc<StructMethod>, st: &mut ClashState, new_exprent: &crate::modules::decompiler::exps::NewExprent) -> Result<()> {
    let node = match ctx.class_node(new_exprent.new_type.val()) {
      Some(n) => n,
      None => return Ok(()),
    };
    let wrapper = match ctx.node_wrapper(node)? {
      Some(w) => w,
      None => return Ok(()),
    };
    let li = ctx.node(node)?.lambda()?.clone();
    let mw = ctx.wrapper(wrapper)?.methods.get_with_key(&li.content_method_key).copied();
    let mt2 = ctx.wrapper(wrapper)?.class_struct.get_method_by_key(&li.content_method_key).cloned();
    let (mw, mt2) = match (mw, mt2) {
      (Some(a), Some(b)) => (a, b),
      _ => return Ok(()),
    };
    let key2 = make_unique_key(&mt2.name, &mt2.descriptor);
    if st.seen_methods.contains(&key2) {
      return Ok(());
    }
    st.seen_methods.insert(key2);

    // the body lives in the arena of the top-level class of the lambda
    let walk = |ctx: &mut Ctx| -> Result<()> {
      let mw_root = ctx.method(mw)?.root;
      let mw_vp = ctx.method(mw)?.varproc;

      // Do lambda parameter rename

      // Calculate which varversions are the parameters
      // This gnarly logic is needed to ensure that the varversions we're looking at are parameters.
      // Notably, lambdas can reference *outer* variables *before* params are listed, this is to handle that case.
      let md = MethodDescriptor::parse(&li.content_method_descriptor)?;
      let start_idx = md.params.len() as i64 - MethodDescriptor::parse(&li.method_descriptor)?.params.len() as i64;
      let mut start: i32 = if li.is_content_method_static { 0 } else { 1 };
      for (i, p) in md.params.iter().enumerate() {
        if i as i64 >= start_idx {
          let vvp = VarVersionPair::new(start, 0);

          // Try to perform a rename
          let original = ctx.varproc(mw_vp)?.get_var_name(vvp).cloned().ok_or_else(|| DecompError::null("lambda parameter without name"))?;
          let name = st.rename(&original);

          // Did we rename? If so, we should add it to the name map and set as clashing
          if original != name {
            ctx.varproc_mut(mw_vp)?.set_clashing_name(vvp, &name);
            st.name_map.insert(VarInMethod { pair: vvp, mt: method_identity(&mt2) }, name);
          }
        }
        start += p.stack_size;
      }

      // Iterate clashing names with the lambda's body, with the context of the outer method
      let mw_root = mw_root.ok_or_else(null_root)?;
      // Propagate current data through to lambda
      let mut vardef = VarDefinitionHelper::new(ctx, mw_root, mt2.clone(), mw_vp, false)?;
      vardef.iterate_clashing_names(ctx, mw_root, &mt2, st, &mut HashSet::new())?;

      for (k, v) in vardef.clashing_names.clone() {
        ctx.varproc_mut(mw_vp)?.set_clashing_name(k, &v);
      }
      Ok(())
    };
    ctx.with_node_arena(node, walk, |_, _, t| Ok(t))?;

    // Pop all the variables we've seen, now that the lambda processing is done
    let id2 = method_identity(&mt2);
    st.name_map.retain(|k, _| k.mt != id2);
    Ok(())
  }

  /// Methods of anonymous classes are renamed with the context of the outer method.
  fn clashing_anonymous(&mut self, ctx: &mut Ctx, st: &mut ClashState, new_exprent: &crate::modules::decompiler::exps::NewExprent) -> Result<()> {
    let node = match ctx.class_node(new_exprent.new_type.val()) {
      Some(n) => n,
      None => return Ok(()),
    };
    let wrapper = match ctx.node_wrapper(node)? {
      Some(w) => w,
      None => return Ok(()),
    };
    let keys: Vec<String> = ctx.wrapper(wrapper)?.methods.keys().iter().flatten().cloned().collect();
    // the methods live in the arena of the top-level class of the anonymous class, which is
    // another file for the anonymous classes of inlined Kotlin functions
    ctx.with_node_arena(node, |ctx| clashing_anonymous_methods(ctx, st, wrapper, keys), |_, _, t| Ok(t))
  }
}

/// `iterateClashingNames(null, ...)` of a method without code: Java fails on the first access of
/// the statement (the JVM message names the parameter of the Java build).
fn null_root() -> DecompError {
  DecompError::null(
    "Cannot invoke \"org.jetbrains.java.decompiler.modules.decompiler.stats.Statement.getVarDefinitions()\" because \"<parameter1>\" is null",
  )
}

/// The method loop of [`VarDefinitionHelper::clashing_anonymous`] (with the arena of the anonymous
/// class active).
fn clashing_anonymous_methods(ctx: &mut Ctx, st: &mut ClashState, wrapper: WrapperId, keys: Vec<String>) -> Result<()> {
  for mth_key in keys {
    let mw = ctx.wrapper(wrapper)?.methods.get_with_key(&mth_key).copied();
    let mt2 = ctx.wrapper(wrapper)?.class_struct.get_method_by_key(&mth_key).cloned();
    let (mw, mt2) = match (mw, mt2) {
      (Some(a), Some(b)) => (a, b),
      _ => continue,
    };
    let key2 = make_unique_key(&mt2.name, &mt2.descriptor);
    if mt2.has_modifier(ACC_SYNTHETIC) || st.seen_methods.contains(&key2) {
      continue;
    }
    st.seen_methods.insert(key2);

    let mw_root = ctx.method(mw)?.root;
    let mw_vp = ctx.method(mw)?.varproc;

    let md = MethodDescriptor::parse(&mt2.descriptor)?;
    let mut start: i32 = if mt2.has_modifier(ACC_STATIC) { 0 } else { 1 };
    let start_idx = start as usize;
    for (i, p) in md.params.iter().enumerate() {
      if i >= start_idx {
        let vvp = VarVersionPair::new(start, 0);

        // Try to perform a rename
        if let Some(original) = ctx.varproc(mw_vp)?.get_var_name(vvp).cloned() {
          let name = st.rename(&original);

          // Did we rename? If so, we should add it to the name map and set as clashing
          if original != name {
            ctx.varproc_mut(mw_vp)?.set_clashing_name(vvp, &name);
            st.name_map.insert(VarInMethod { pair: vvp, mt: method_identity(&mt2) }, name);
          }
        }
      }

      start += p.stack_size;
    }

    // Iterate clashing names with the lambda's body, with the context of the outer method
    let mw_root = mw_root.ok_or_else(null_root)?;
    // Propagate current data through to method
    let mut vardef = VarDefinitionHelper::new(ctx, mw_root, mt2.clone(), mw_vp, false)?;
    vardef.iterate_clashing_names(ctx, mw_root, &mt2, st, &mut HashSet::new())?;

    for (k, v) in vardef.clashing_names.clone() {
      ctx.varproc_mut(mw_vp)?.set_clashing_name(k, &v);
    }

    // Pop all the variables we've seen, now that the lambda processing is done
    let id2 = method_identity(&mt2);
    st.name_map.retain(|k, _| k.mt != id2);
  }
  Ok(())
}

impl ClashState {
  /// `varDefinitions.computeIfAbsent(key, ...)` (a `null` parent is a valid key in Java, see
  /// [`parent_key`])
  fn defs_of(&mut self, key: StatKey) -> &mut HashSet<VarInMethod> {
    self.var_definitions.entry(key).or_default()
  }

  fn clear_statement(&mut self, st: StatKey) {
    if let Some(removed) = self.var_definitions.remove(&st) {
      for vvp in &removed {
        self.live_var_defs.remove(vvp);
        self.name_map.remove(vvp);
      }
    }
  }

  /// `rename(nameMap, name, liveVarDefs)`
  fn rename(&self, name: &str) -> String {
    let mut name = name.to_string();
    let mut guard = 0usize;
    while self.live_var_defs.iter().any(|d| self.name_map.get(d).map(|n| *n == name).unwrap_or(false)) {
      name.push('x');
      guard += 1;
      if guard > 100_000 {
        break;
      }
    }
    name
  }
}

/// Finds the case statement that the given statement belongs to
fn find_case_owning(ctx: &Ctx, stat: StatId, switch_stat: StatId) -> Result<Option<StatId>> {
  for case_statement in ctx.s(switch_stat)?.as_switch().map(|d| d.case_statements.clone()).unwrap_or_default() {
    if ctx.contains_statement(case_statement, stat)? {
      return Ok(Some(case_statement));
    }
  }
  Ok(None)
}

/// Finds the owner of a statement, skipping if statement first statements as they are placed above the actual if statement
fn direct_parent(ctx: &Ctx, stat: StatId) -> Result<Option<StatId>> {
  let mut parent = ctx.s(stat)?.parent;
  let mut guard = 0usize;
  while let Some(p) = parent {
    let s = ctx.s(p)?;
    let skip = s.type_ == StatementType::Sequence || (s.first == Some(stat) && s.type_ == StatementType::If);
    if !skip {
      break;
    }
    parent = s.parent;
    guard += 1;
    if guard > ctx.arena.stats.len() + 1 {
      return Err(DecompError::illegal_state("cyclic statement tree"));
    }
  }
  Ok(parent)
}
