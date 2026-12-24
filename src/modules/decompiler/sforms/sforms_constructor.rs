//! Port of `SFormsConstructor` with its two variants `SSAConstructorSparseEx` (plain SSA)
//! and `SSAUConstructorSparseEx` (SSA with use nodes), plus the `processSforms` methods
//! of the expressions.

use foldhash::{HashMap, HashMapExt};
use smallvec::SmallVec;
use std::cell::RefCell;

use crate::util::IndexMap;

use crate::code::code_constants::ACC_STATIC;
use crate::error::{DecompError, Result};
use crate::ir::ctx::Ctx;
use crate::ir::{ExprId, StatId};
use crate::modules::decompiler::exps::{ops, pattern, ExprKind, FunctionType, STACK_BASE};
use crate::modules::decompiler::flow::direct_graph::{DNodeId, DirectEdgeType, DirectGraph, DirectNode, DirectNodeType};
use crate::modules::decompiler::flow::flatten_statements_helper::FlattenStatementsHelper;
use crate::modules::decompiler::sforms::var_map::{VarMap, VersionSet};
use crate::modules::decompiler::sforms::var_map_holder::VarMapHolder;
use crate::modules::decompiler::stats::StatKind;
use crate::modules::decompiler::vars::var_version_pair::VarVersionPair;
use crate::modules::decompiler::vars::var_versions_graph::{VNode, VarVersionState, VarVersionsGraph};
use crate::structs::gen::var_type::CodeType;
use crate::structs::struct_class::StructMethod;
use crate::util::depth;

/// State of `SSAConstructorSparseEx`.
#[derive(Default)]
pub struct SsaData {
  /// (var, version) -> versions
  pub phi: IndexMap<VarVersionPair, VersionSet>,
}

/// State of `SSAUConstructorSparseEx`.
#[derive(Default)]
pub struct SsauData {
  /// track assignments for finding effectively final vars (left var, right var)
  pub var_assignment_map: HashMap<VarVersionPair, VarVersionPair>,
  /// version, protected ranges (catch, finally)
  pub map_version_first_range: HashMap<VarVersionPair, i32>,
  /// versions memory dependencies
  pub ssu_versions: VarVersionsGraph,
  /// field access vars (exprent, var id)
  pub map_field_vars: HashMap<ExprId, i32>,
  /// field access counter
  field_var_counter: i32,
}

// one instance per constructor: the size difference of the variants does not matter
#[allow(clippy::large_enum_variant)]
pub enum SFormsKind {
  Ssa(SsaData),
  Ssau(SsauData),
}

/// The tables of a dropped constructor, cleared, for the next construction of the thread: the SSA
/// form is built again and again (every pass of the stack variable simplification), and the
/// tables would otherwise grow from nothing every time.
#[derive(Default)]
struct SpareTables {
  maps: [Vec<Option<VarMap>>; 4],
  lastversion: HashMap<i32, i32>,
  read_count: HashMap<VarVersionPair, i32>,
  keys: Vec<bool>,
  /// number of node keys the tables were used for (the larger tables are kept)
  size: usize,
}

/// The tables of constructions with more node keys or variables are not kept (the memory of one
/// huge method).
const SPARE_MAX_KEYS: usize = 1024;
const SPARE_MAX_VARS: usize = 4096;

thread_local! {
  static SPARE_TABLES: RefCell<Option<SpareTables>> = const { RefCell::new(None) };
}

/// Frees the spare tables of the thread.
pub fn release_spares() {
  let _ = SPARE_TABLES.try_with(|slot| slot.try_borrow_mut().map(|mut s| *s = None));
}

pub struct SFormsConstructor {
  pub track_field_vars: bool,
  pub track_direct_assignments: bool,
  track_read_counts: bool,
  /// True only while the first sweep can still establish independent node transfers.
  incremental_candidate: bool,

  // all node maps are by node key (see `DirectNode.key`)
  // node id -> var -> version (direct branch)
  out_var_versions: NodeMaps,
  // node id -> var -> version (negative branch)
  out_neg_var_versions: NodeMaps,
  // node id -> var -> version
  extra_var_versions: NodeMaps,
  // node id -> var -> version
  catchable_versions: NodeMaps,
  // var -> version
  lastversion: HashMap<i32, i32>,
  read_count: HashMap<VarVersionPair, i32>,
  /// the buffer of the sets of updated nodes (`KeySet`)
  key_buffer: Vec<bool>,

  current_catchable_map: Option<VarMap>,

  pub root: Option<StatId>,
  pub dgraph: DirectGraph,

  pub kind: SFormsKind,
}

impl Drop for SFormsConstructor {
  fn drop(&mut self) {
    let keys = self.out_var_versions.0.capacity().max(self.key_buffer.capacity());
    let vars = self.lastversion.capacity().max(self.read_count.capacity());
    if keys == 0 || keys > SPARE_MAX_KEYS || vars > SPARE_MAX_VARS {
      return;
    }
    let mut spare = SpareTables {
      maps: [
        std::mem::take(&mut self.out_var_versions.0),
        std::mem::take(&mut self.out_neg_var_versions.0),
        std::mem::take(&mut self.extra_var_versions.0),
        std::mem::take(&mut self.catchable_versions.0),
      ],
      lastversion: std::mem::take(&mut self.lastversion),
      read_count: std::mem::take(&mut self.read_count),
      keys: std::mem::take(&mut self.key_buffer),
      size: keys,
    };
    for maps in &mut spare.maps {
      maps.clear();
    }
    spare.lastversion.clear();
    spare.read_count.clear();
    spare.keys.clear();
    let _ = SPARE_TABLES.try_with(|slot| {
      if let Ok(mut slot) = slot.try_borrow_mut() {
        // the larger tables are kept
        if slot.as_ref().is_none_or(|old| old.size < keys) {
          *slot = Some(spare);
        }
      }
    });
  }
}

impl SFormsConstructor {
  /// `new SSAConstructorSparseEx()`
  pub fn new_ssa() -> Self {
    Self::with_kind(false, false, SFormsKind::Ssa(SsaData::default()))
  }

  /// `new SSAUConstructorSparseEx()`
  pub fn new_ssau() -> Self {
    Self::with_kind(
      true,
      true,
      SFormsKind::Ssau(SsauData { field_var_counter: -1, ssu_versions: VarVersionsGraph::new(), ..SsauData::default() }),
    )
  }

  /// For passes that do not look up the number of reads of a version.
  pub(crate) fn without_read_counts(mut self) -> Self {
    self.track_read_counts = false;
    self
  }

  fn with_kind(track_field_vars: bool, track_direct_assignments: bool, kind: SFormsKind) -> Self {
    // the tables of the last construction of the thread, if any
    let spare = SPARE_TABLES.try_with(|slot| slot.try_borrow_mut().ok().and_then(|mut s| s.take())).ok().flatten().unwrap_or_default();
    let [out_maps, out_neg_maps, extra_maps, catchable_maps] = spare.maps;
    SFormsConstructor {
      track_field_vars,
      track_direct_assignments,
      track_read_counts: true,
      incremental_candidate: false,
      out_var_versions: NodeMaps(out_maps),
      out_neg_var_versions: NodeMaps(out_neg_maps),
      extra_var_versions: NodeMaps(extra_maps),
      catchable_versions: NodeMaps(catchable_maps),
      lastversion: spare.lastversion,
      read_count: spare.read_count,
      key_buffer: spare.keys,
      current_catchable_map: None,
      root: None,
      // (replaced by the graph that is built: no buffers taken)
      dgraph: DirectGraph::default(),
      kind,
    }
  }

  pub fn ssa(&self) -> Result<&SsaData> {
    match &self.kind {
      SFormsKind::Ssa(d) => Ok(d),
      SFormsKind::Ssau(_) => Err(DecompError::class_cast("not an SSA constructor")),
    }
  }

  pub fn ssau(&self) -> Result<&SsauData> {
    match &self.kind {
      SFormsKind::Ssau(d) => Ok(d),
      SFormsKind::Ssa(_) => Err(DecompError::class_cast("not an SSAU constructor")),
    }
  }

  pub fn ssau_mut(&mut self) -> Result<&mut SsauData> {
    match &mut self.kind {
      SFormsKind::Ssau(d) => Ok(d),
      SFormsKind::Ssa(_) => Err(DecompError::class_cast("not an SSAU constructor")),
    }
  }

  pub fn is_ssau(&self) -> bool {
    matches!(self.kind, SFormsKind::Ssau(_))
  }

  /// `splitVariables(root, mt)`
  pub fn split_variables(&mut self, ctx: &mut Ctx, root: StatId, mt: &StructMethod) -> Result<()> {
    self.root = Some(root);

    let mut flatthelper = FlattenStatementsHelper::new();
    self.dgraph = flatthelper.build_direct_graph(ctx, root)?;

    let first = self.dgraph.first()?;
    let first_id = self.dgraph.node(first)?.key;
    let first_map = self.create_first_map(ctx, mt)?;
    self.extra_var_versions.insert(first_id, first_map);

    self.set_catch_maps(ctx, root, &flatthelper)?;
    drop(flatthelper);

    self.propagate(ctx)
  }

  fn propagate(&mut self, ctx: &mut Ctx) -> Result<()> {
    let keys = self.dgraph.key_count();
    self.out_var_versions.reserve(keys);
    if !self.dgraph.map_neg_if_branch.is_empty() {
      self.out_neg_var_versions.reserve(keys);
    }
    // Read counts include every sweep, even when the input did not change. Unreachable
    // nodes do not schedule their successors, and duplicate keys share an output slot.
    self.incremental_candidate = !self.track_read_counts && self.dgraph.extra_nodes.is_empty() && keys == self.dgraph.store_len();
    let mut updated = KeySet::with_buffer(std::mem::take(&mut self.key_buffer), keys);
    self.ssa_statements(ctx, &mut updated, Sweep::Full)?;
    let incremental = std::mem::take(&mut self.incremental_candidate);
    let repeat = if incremental { Sweep::Changed } else { Sweep::Full };
    let mut guard = 0usize;
    while !updated.is_empty() {
      guard += 1;
      if guard > 100_000 {
        return Err(DecompError::illegal_state("SSA construction does not terminate"));
      }
      self.ssa_statements(ctx, &mut updated, repeat)?;
    }

    if self.is_ssau() {
      // In incremental mode each live map already reflects its node's last input.
      if !incremental {
        self.ssa_statements(ctx, &mut updated, Sweep::Live)?;
      }
      self.ssau_mut()?.ssu_versions.init_dominators()?;
    }
    self.key_buffer = updated.into_buffer();
    // Only propagation reads node outputs. Release their entries before rewriting
    // expressions, retaining the table buffers for the next construction.
    self.out_var_versions.0.clear();
    self.out_neg_var_versions.0.clear();
    self.catchable_versions.0.clear();
    self.extra_var_versions.0.clear();
    Ok(())
  }

  fn ssa_statements(&mut self, ctx: &mut Ctx, updated: &mut KeySet, sweep: Sweep) -> Result<()> {
    let calc_live_vars = sweep == Sweep::Live || (sweep == Sweep::Changed && self.is_ssau());
    // (the graph is not changed during the construction: no copy of the node list)
    let mut index = 0;
    while let Some(&node) = self.dgraph.nodes.get(index) {
      if sweep == Sweep::Changed && updated.is_empty() {
        break;
      }
      index += 1;
      let n = self.dgraph.node(node)?;
      let (node_id, node_type, statement) = (n.key, n.type_, n.statement);

      // Preserve reverse postorder. A forward edge schedules work in this sweep,
      // while a back edge leaves the bit set until the next sweep.
      if !updated.remove(node_id) && sweep == Sweep::Changed {
        continue;
      }
      // The input map is merged again on every visit and consumed here.
      let varmap = self.merge_in_var_maps(n)?;
      self.current_catchable_map = if n.has_successors(DirectEdgeType::Exception) {
        // Exception edges observe intermediate writes even if the normal output is unchanged.
        self.incremental_candidate = false;
        Some(varmap.regular_vars_only())
      } else {
        None
      };
      let mut varmaps = VarMapHolder::of_normal_owned(varmap);

      let exprents = self.dgraph.exprents_inline(ctx, node)?;
      let foreach_var = node_type == DirectNodeType::ForeachVardef
        && match exprents.first() {
          Some(e) => ctx.e(*e)?.is_var(),
          None => false,
        };

      if foreach_var {
        // Foreach init node: mark as assignment!
        if let Some(e) = exprents.first() {
          let normal = varmaps.get_normal()?;
          self.update_var_exprent(ctx, *e, Some(statement), normal, calc_live_vars)?;
        }
      } else {
        for expr in exprents {
          varmaps.to_normal(); // make sure we are in normal form
          self.process_sforms(ctx, expr, &mut varmaps, Some(statement), calc_live_vars)?;
        }
      }

      if let Some(m) = self.current_catchable_map.take() {
        self.catchable_versions.insert(node_id, m);
      }

      if self.has_updated(node_id, &varmaps) {
        let (positive, negative) = varmaps.into_parts();
        if self.dgraph.map_neg_if_branch.contains_key(&node_id) {
          self.out_neg_var_versions.insert(node_id, negative.unwrap_or_else(|| positive.clone()));
        }
        self.out_var_versions.insert(node_id, positive);

        // Don't update the node if it wasn't discovered normally, as that can lead to infinite recursion due to bad ordering!
        if !self.dgraph.extra_nodes.contains(&node) {
          let n = self.dgraph.node(node)?;
          for nd in n.successors(DirectEdgeType::Regular) {
            updated.insert(self.dgraph.node(nd.destination)?.key);
          }
          for nd in n.successors(DirectEdgeType::Exception) {
            updated.insert(self.dgraph.node(nd.destination)?.key);
          }
        }
      }
    }
    Ok(())
  }

  // --------------------------------------------------------------------------
  // abstract methods
  // --------------------------------------------------------------------------

  /// `getOrCreatePhantom(var)`
  pub fn get_or_create_phantom(&mut self, pair: VarVersionPair) -> Result<VarVersionPair> {
    if !self.is_ssau() {
      return Ok(pair);
    }
    let var_node = self.ssau()?.ssu_versions.get(pair).ok_or_else(|| DecompError::null(format!("no node for {}", pair)))?;
    let (var, phantom) = {
      let n = self.ssau()?.ssu_versions.node(var_node)?;
      (n.var, n.phantom_node)
    };
    match phantom {
      Some(p) => Ok(self.ssau()?.ssu_versions.node(p)?.as_pair()),
      None => {
        let phantom_node = self.create_new_node(var, VarVersionState::Phantom)?;
        let d = self.ssau_mut()?;
        d.ssu_versions.node_mut(var_node)?.phantom_node = Some(phantom_node);
        d.ssu_versions.node_mut(phantom_node)?.phantom_parent_node = Some(var_node);
        Ok(d.ssu_versions.node(phantom_node)?.as_pair())
      }
    }
  }

  /// `markDirectAssignment(left, right)`
  pub fn mark_direct_assignment(&mut self, left: VarVersionPair, right: VarVersionPair) -> Result<()> {
    if let SFormsKind::Ssau(d) = &mut self.kind {
      d.var_assignment_map.insert(left, right);
    }
    Ok(())
  }

  /// `getFieldIndex(field)`
  pub fn get_field_index(&mut self, field: ExprId) -> Result<i32> {
    match &mut self.kind {
      SFormsKind::Ssa(_) => Ok(-1),
      SFormsKind::Ssau(d) => {
        if let Some(i) = d.map_field_vars.get(&field) {
          return Ok(*i);
        }
        let index = d.field_var_counter;
        d.field_var_counter -= 1;
        d.map_field_vars.insert(field, index);
        // ssu graph
        d.ssu_versions.create_node(VarVersionPair::new(index, 1), None);
        Ok(index)
      }
    }
  }

  /// `initParameter(varIndex, varMap, isCatchVar)`
  fn init_parameter(&mut self, ctx: &Ctx, var_index: i32, var_map: &mut VarMap, is_catch_var: bool) -> Result<()> {
    let root = self.root;
    if self.is_ssau() {
      let state = if is_catch_var { VarVersionState::Catch } else { VarVersionState::Param };
      let node = self.create_new_node_at(ctx, var_index, root, state)?;
      let pair = self.ssau()?.ssu_versions.node(node)?.as_pair();
      var_map.set_current_var(pair.var, pair.version);
    } else {
      let version = self.get_next_free_version(ctx, var_index, root)?; // == 1
      var_map.set_current_var(var_index, version);
    }
    Ok(())
  }

  /// `getNextFreeVersion(var, stat)`
  fn get_next_free_version(&mut self, ctx: &Ctx, var: i32, stat: Option<StatId>) -> Result<i32> {
    let v = self.lastversion.entry(var).or_insert(0);
    *v += 1;
    let next_version = *v;

    if let SFormsKind::Ssau(d) = &mut self.kind {
      // save the first protected range, containing current statement
      if let Some(stat) = stat {
        if let Some(first_range) = get_first_protected_range(ctx, stat)? {
          let id = ctx.s(first_range)?.id;
          d.map_version_first_range.insert(VarVersionPair::new(var, next_version), id);
        }
      }
    }
    Ok(next_version)
  }

  /// `createNewNode(var, null, state)`: a node without statement (phantom versions).
  fn create_new_node(&mut self, var: i32, state: VarVersionState) -> Result<VNode> {
    let v = self.lastversion.entry(var).or_insert(0);
    *v += 1;
    let version = *v;
    let d = self.ssau_mut()?;
    let node = d.ssu_versions.create_node(VarVersionPair::new(var, version), None);
    d.ssu_versions.node_mut(node)?.state = Some(state);
    Ok(node)
  }

  fn create_new_node_at(&mut self, ctx: &Ctx, var: i32, stat: Option<StatId>, state: VarVersionState) -> Result<VNode> {
    let version = self.get_next_free_version(ctx, var, stat)?;
    let d = self.ssau_mut()?;
    let node = d.ssu_versions.create_node(VarVersionPair::new(var, version), None);
    d.ssu_versions.node_mut(node)?.state = Some(state);
    Ok(node)
  }

  fn create_read(&mut self, ctx: &Ctx, node: VNode, stat: Option<StatId>) -> Result<VNode> {
    let var = self.ssau()?.ssu_versions.node(node)?.var;
    let read = self.create_new_node_at(ctx, var, stat, VarVersionState::Read)?;
    self.ssau_mut()?.ssu_versions.make_read_edge(read, node)?;
    Ok(read)
  }

  /// A new SSAU version has exactly one expression at its creation site. Capture
  /// the incoming map there without a second graph sweep or a version lookup.
  fn initial_node_version(&mut self, node: VNode, var_map: &VarMap) -> Result<i32> {
    let capture = self.incremental_candidate;
    let n = self.ssau_mut()?.ssu_versions.node_mut(node)?;
    if capture {
      n.live = Some(var_map.clone());
    }
    Ok(n.version)
  }

  fn update_live_map(&mut self, pair: VarVersionPair, var_map: &VarMap, calc_live_vars: bool) -> Result<()> {
    if calc_live_vars {
      if let SFormsKind::Ssau(d) = &mut self.kind {
        let node = d.ssu_versions.get(pair).ok_or_else(|| DecompError::null(format!("no node for {}", pair)))?;
        d.ssu_versions.node_mut(node)?.live = Some(var_map.clone());
      }
    }
    Ok(())
  }

  // --------------------------------------------------------------------------
  // reads and writes
  // --------------------------------------------------------------------------

  fn read_var(&mut self, ctx: &mut Ctx, var: ExprId, pair: VarVersionPair, stat: Option<StatId>, varmap: &mut VarMap, calc_live_vars: bool) -> Result<()> {
    // An already versioned expression in the first sweep can be shared by several
    // nodes. Their effects are not described by control-flow edges alone.
    if pair.version != 0 {
      self.incremental_candidate = false;
    }
    let pair = match varmap.get(pair.var) {
      Some(versions) if versions.len() == 1 => {
        let version = versions.first().copied().unwrap_or(0);
        self.var_read_single_version(ctx, stat, calc_live_vars, var, varmap, pair, version)?
      }
      Some(versions) if !versions.is_empty() => self.var_read_multiple_versions(ctx, stat, calc_live_vars, var, varmap, pair, versions.clone())?,
      // No discovered assignments yet.
      _ => self.assign_var(ctx, var, pair, stat, varmap, calc_live_vars)?,
    };

    if self.track_read_counts {
      *self.read_count.entry(pair).or_insert(0) += 1;
    }
    Ok(())
  }

  #[allow(clippy::too_many_arguments)]
  fn var_read_single_version(
    &mut self,
    ctx: &mut Ctx,
    stat: Option<StatId>,
    calc_live_vars: bool,
    var: ExprId,
    varmap: &mut VarMap,
    pair: VarVersionPair,
    last_version: i32,
  ) -> Result<VarVersionPair> {
    if !self.is_ssau() {
      // simply copy the version
      set_version(ctx, var, last_version)?;
      return Ok(VarVersionPair::new(pair.var, last_version));
    }

    let version = if pair.version == 0 {
      // first time processing this exprent
      let previous_node = self
        .ssau()?
        .ssu_versions
        .get(VarVersionPair::new(pair.var, last_version))
        .ok_or_else(|| DecompError::null("missing var version node"))?;
      let use_node = self.create_read(ctx, previous_node, stat)?;
      let v = self.initial_node_version(use_node, varmap)?;
      set_version(ctx, var, v)?;
      v
    } else {
      pair.version
    };

    self.update_live_map(pair, varmap, calc_live_vars)?;
    varmap.set_current_var(pair.var, version); // update the current var to the usage version
    Ok(VarVersionPair::new(pair.var, version))
  }

  #[allow(clippy::too_many_arguments)]
  fn var_read_multiple_versions(
    &mut self,
    ctx: &mut Ctx,
    stat: Option<StatId>,
    calc_live_vars: bool,
    var: ExprId,
    varmap: &mut VarMap,
    mut pair: VarVersionPair,
    versions: VersionSet,
  ) -> Result<VarVersionPair> {
    if !self.is_ssau() {
      let has_phi = matches!(&self.kind, SFormsKind::Ssa(d) if d.phi.contains_key(&pair));
      if pair.version != 0 && has_phi {
        // keep phi node up to date of all inputs
        if let SFormsKind::Ssa(d) = &mut self.kind {
          if let Some(p) = d.phi.get_mut(&pair) {
            p.union_with(&versions);
          }
        }
      } else {
        // increase version
        pair.version = self.get_next_free_version(ctx, pair.var, stat)?;
        set_version(ctx, var, pair.version)?;
        // create new phi node
        if let SFormsKind::Ssa(d) = &mut self.kind {
          d.phi.insert(pair, versions);
        }
      }
      varmap.set_current_var(pair.var, pair.version); // update varMap to the phi version
      return Ok(pair);
    }

    if pair.version == 0 {
      // first time processing this exprent
      let node = self.create_new_node_at(ctx, pair.var, stat, VarVersionState::Phi)?;
      pair.version = self.initial_node_version(node, varmap)?;
      set_version(ctx, var, pair.version)?;
    }
    self.update_live_map(pair, varmap, calc_live_vars)?;

    varmap.set_current_var(pair.var, pair.version); // update varmap to the usage version
    self.create_or_update_phi_node(ctx, pair, &versions, stat)?;
    Ok(pair)
  }

  // SSAU only
  fn create_or_update_phi_node(&mut self, ctx: &Ctx, phivar: VarVersionPair, vers: &VersionSet, stat: Option<StatId>) -> Result<()> {
    // the versions of the inputs kept (only looked up: sorted below)
    let mut old_nodes: SmallVec<[i32; 8]> = SmallVec::new();

    // ssu graph
    let phi_node = self.ssau()?.ssu_versions.get(phivar).ok_or_else(|| DecompError::null("missing phi node"))?;
    let preds: SmallVec<[VNode; 4]> = self.ssau()?.ssu_versions.node(phi_node)?.predecessors.iter().copied().collect();
    if preds.is_empty() {
      // fresh phi node
    } else if preds.len() == 1 {
      // not yet a phi node
      let d = self.ssau_mut()?;
      d.ssu_versions.node_mut(phi_node)?.state = Some(VarVersionState::Phi);
      let single = d.ssu_versions.node(phi_node)?.get_single_predecessor()?;
      d.ssu_versions.remove_successor(single, phi_node)?;
      d.ssu_versions.node_mut(phi_node)?.predecessors.clear();
    } else {
      for source in preds {
        // source is the read node, the version in the varmap is the version it read from
        let d = self.ssau_mut()?;
        let src_pred = d.ssu_versions.node(source)?.get_single_predecessor()?;
        let verssrc = d.ssu_versions.node(src_pred)?.version;
        if !vers.contains(&verssrc) {
          d.ssu_versions.remove_successor(source, phi_node)?;
          d.ssu_versions.remove_predecessor(phi_node, source)?;
          d.ssu_versions.node_mut(source)?.state = Some(VarVersionState::DeadRead);
        } else {
          old_nodes.push(verssrc);
        }
      }
    }
    old_nodes.sort_unstable();

    for ver in vers {
      if old_nodes.binary_search(ver).is_ok() {
        continue;
      }
      let pre_node = self
        .ssau()?
        .ssu_versions
        .get(VarVersionPair::new(phivar.var, *ver))
        .ok_or_else(|| DecompError::null("missing var version node"))?;
      let temp_node = self.create_read(ctx, pre_node, stat)?;
      self.ssau_mut()?.ssu_versions.make_read_edge(phi_node, temp_node)?;
    }
    Ok(())
  }

  /// `updateVarExprent(varassign, stat, varmap, calcLiveVars)`: declaration of a variable.
  pub fn update_var_exprent(&mut self, ctx: &mut Ctx, varassign: ExprId, stat: Option<StatId>, varmap: &mut VarMap, calc_live_vars: bool) -> Result<()> {
    let pair = var_pair(ctx, varassign)?;
    self.assign_var(ctx, varassign, pair, stat, varmap, calc_live_vars)?;
    Ok(())
  }

  fn assign_var(
    &mut self,
    ctx: &mut Ctx,
    var: ExprId,
    mut pair: VarVersionPair,
    stat: Option<StatId>,
    varmap: &mut VarMap,
    calc_live_vars: bool,
  ) -> Result<VarVersionPair> {
    if pair.version == 0 {
      pair.version = if self.is_ssau() {
        let node = self.create_new_node_at(ctx, pair.var, stat, VarVersionState::Write)?;
        self.initial_node_version(node, varmap)?
      } else {
        self.get_next_free_version(ctx, pair.var, stat)?
      };
      set_version(ctx, var, pair.version)?;
    } else {
      // The same shared-expression check as for reads.
      self.incremental_candidate = false;
    }
    self.update_live_map(pair, varmap, calc_live_vars)?;

    varmap.set_current_var(pair.var, pair.version);

    // update catchables map for normal vars only
    if (0..STACK_BASE).contains(&pair.var) {
      if let Some(set) = self.current_catchable_map.as_mut().and_then(|map| map.get_mut(pair.var)) {
        set.insert(pair.version);
      }
    }
    Ok(pair)
  }

  /// `fieldRead(field, varmap)`: a read of a field variable.
  pub fn field_read(&mut self, field: ExprId, varmap: &mut VarMap) -> Result<()> {
    if self.track_field_vars {
      let index = self.get_field_index(field)?;
      varmap.set_current_var(index, 1);
    }
    Ok(())
  }

  // --------------------------------------------------------------------------
  // map handling
  // --------------------------------------------------------------------------

  fn merge_in_var_maps(&self, n: &DirectNode) -> Result<VarMap> {
    let mut map_new = VarMap::new();
    let node_id = n.key;

    for pred in n.predecessors(DirectEdgeType::Regular) {
      if let Some(map_out) = self.predecessor_out_map(n, pred.source)? {
        if map_new.is_empty() {
          map_new = map_out.clone();
        } else {
          map_new.union(map_out);
        }
      }
    }

    for pred in n.predecessors(DirectEdgeType::Exception) {
      // TODO: interact with finally?
      let pid = self.dgraph.node(pred.source)?.key;
      if let Some(map_out) = self.catchable_versions.get(pid) {
        if map_new.is_empty() {
          map_new = map_out.clone();
        } else {
          map_new.union(map_out);
        }
      }
    }

    if let Some(map_extra) = self.extra_var_versions.get(node_id) {
      if map_new.is_empty() {
        map_new = map_extra.clone();
      } else {
        map_new.union(map_extra);
      }
    }

    Ok(map_new)
  }

  fn predecessor_out_map(&self, n: &DirectNode, pred: DNodeId) -> Result<Option<&VarMap>> {
    let p = self.dgraph.node(pred)?;
    if n.try_finally != p.try_finally {
      let entering_try = match n.try_finally {
        Some(tf) => {
          let tfn = self.dgraph.node(tf)?;
          tfn.type_ == DirectNodeType::Finally && tfn.try_finally == p.try_finally
        }
        None => false,
      };
      if !entering_try && p.type_ != DirectNodeType::Finally {
        // Validate the chain when leaving a protected region. Java looks up the input
        // under "<statement id>_FINALLY", a key no node uses, so no diff applies.
        let mut finally_node = p.try_finally;
        let mut guard = 0usize;
        while finally_node != n.try_finally {
          let fnode = finally_node.ok_or_else(|| DecompError::null("Null not expected here"))?;
          finally_node = self.dgraph.node(fnode)?.try_finally;
          guard += 1;
          if guard > self.dgraph.store_len() + 1 {
            return Err(DecompError::illegal_state("cyclic finally nodes"));
          }
        }
      }
    }

    Ok(if self.dgraph.map_neg_if_branch.get(&p.key) == Some(&n.key) {
      self.out_neg_var_versions.get(p.key)
    } else {
      self.out_var_versions.get(p.key)
    })
  }

  fn has_updated(&self, node_id: u32, varmaps: &VarMapHolder) -> bool {
    self.out_var_versions.get(node_id) != Some(varmaps.get_if_true())
      || (self.out_neg_var_versions.get(node_id).map(|m| m != varmaps.get_if_false()).unwrap_or(false))
  }

  // TODO: these could instead be VarExprents / PatternExprents in the catch dnode
  fn set_catch_maps(&mut self, ctx: &Ctx, stat: StatId, flatthelper: &FlattenStatementsHelper) -> Result<()> {
    let _g = depth::guard()?;
    let statement = ctx.s(stat)?;
    let lst_vars = match &statement.kind {
      StatKind::CatchAll(d) => Some(d.vars.as_slice()),
      StatKind::TryCatch(d) => Some(d.vars.as_slice()),
      _ => None,
    };

    let stats = statement.stats.as_slice();
    if let Some(lst_vars) = lst_vars {
      for (i, &st) in stats.iter().skip(1).enumerate() {
        let var = *lst_vars.get(i).ok_or_else(|| DecompError::index(format!("Index {} out of bounds", i)))?;
        let mut map = VarMap::new();
        self.init_parameter(ctx, var_pair(ctx, var)?.var, &mut map, true)?;

        let node = flatthelper.get_direct_node(st).ok_or_else(|| DecompError::null("catch block without direct node"))?;
        let id = self.dgraph.node(node)?.key;
        self.extra_var_versions.insert(id, map);
      }
    }

    for &st in stats {
      self.set_catch_maps(ctx, st, flatthelper)?;
    }
    Ok(())
  }

  fn create_first_map(&mut self, ctx: &Ctx, mt: &StructMethod) -> Result<VarMap> {
    let has_this = !mt.has_modifier(ACC_STATIC);
    let md = mt.parsed_descriptor()?;
    let mut var_map = VarMap::with_capacity(md.params.len() + usize::from(has_this));
    let mut var_index = 0i32;
    if has_this {
      self.init_parameter(ctx, 0, &mut var_map, false)?;
      var_index = 1;
    }
    for param in md.params.iter() {
      self.init_parameter(ctx, var_index, &mut var_map, false)?;
      var_index += param.stack_size;
    }
    Ok(var_map)
  }

  pub fn get_read_count(&self, var: VarVersionPair) -> i32 {
    self.read_count.get(&var).copied().unwrap_or(0)
  }

  /// `getLiveVarVersionsMap(varVersion)` (SSAU)
  pub fn get_live_var_versions_map(&self, var_version: VarVersionPair) -> Result<Option<VarMap>> {
    let d = self.ssau()?;
    Ok(match d.ssu_versions.get(var_version) {
      Some(n) => Some(d.ssu_versions.node(n)?.live.clone().unwrap_or_default()),
      None => None,
    })
  }

  /// `getSimpleReversePhiLookup()` (SSA): simple union find over the phi nodes.
  pub fn get_simple_reverse_phi_lookup(&self) -> Result<HashMap<VarVersionPair, i32>> {
    let phi = &self.ssa()?.phi;
    let mut ret: HashMap<VarVersionPair, i32> = HashMap::new();

    let find = |ret: &HashMap<VarVersionPair, i32>, mut p: VarVersionPair| -> VarVersionPair {
      let mut guard = 0usize;
      while let Some(version) = ret.get(&p).copied() {
        if version == p.version {
          break;
        }
        p = VarVersionPair::new(p.var, version);
        guard += 1;
        if guard > 1_000_000 {
          break;
        }
      }
      p
    };

    for (key, versions) in phi {
      let index = key.var;
      let mut left = find(&ret, *key);

      for ver in versions {
        let right = find(&ret, VarVersionPair::new(index, *ver));
        if left.version != right.version {
          if right.version < left.version {
            ret.insert(left, right.version);
            left = right;
          } else {
            ret.insert(right, left.version);
          }
        }
      }
    }

    // fully flatten each version
    for key in phi.keys() {
      let pair = find(&ret, *key);
      ret.insert(*key, pair.version);
    }
    Ok(ret)
  }

  // --------------------------------------------------------------------------
  // processSforms of the expressions
  // --------------------------------------------------------------------------

  /// `Exprent.processSforms(constructor, varMaps, stat, calcLiveVars)`
  pub fn process_sforms(&mut self, ctx: &mut Ctx, expr: ExprId, var_maps: &mut VarMapHolder, stat: Option<StatId>, calc_live_vars: bool) -> Result<()> {
    let _g = depth::guard()?;
    match &ctx.e(expr)?.kind {
      ExprKind::Assignment(a) => {
        let (dest, right, conditional) = (a.left, a.right, a.cond_type.is_some());
        match &ctx.e(dest)?.kind {
          ExprKind::Var(_) => {
            if conditional {
              self.process_sforms(ctx, dest, var_maps, stat, calc_live_vars)?;
              self.process_sforms(ctx, right, var_maps, stat, calc_live_vars)?;

              // make sure we are in normal form (eg `x &= ...`)
              let pair = var_pair(ctx, dest)?;
              let phantom = self.get_or_create_phantom(pair)?;
              var_maps.to_normal().set_current_var(phantom.var, phantom.version);
            } else {
              self.process_sforms(ctx, right, var_maps, stat, calc_live_vars)?;
              let normal = var_maps.to_normal();
              self.update_var_exprent(ctx, dest, stat, normal, calc_live_vars)?;

              if self.track_direct_assignments {
                let left = var_pair(ctx, dest)?;
                match &ctx.e(right)?.kind {
                  ExprKind::Var(_) => {
                    let right = var_pair(ctx, right)?;
                    self.mark_direct_assignment(left, right)?;
                  }
                  ExprKind::Field(_) => {
                    let index = self.get_field_index(right)?;
                    self.mark_direct_assignment(left, VarVersionPair::new(index, 0))?;
                  }
                  _ => {}
                }
              }
            }
          }
          ExprKind::Field(_) => {
            self.process_sforms(ctx, dest, var_maps, stat, calc_live_vars)?;
            var_maps.assert_is_normal()?; // the left side of an assignment can't be a boolean expression
            self.process_sforms(ctx, right, var_maps, stat, calc_live_vars)?;
            var_maps.to_normal();
            // assignment to a field resets all fields. (could be more precise, but this is easier)
            var_maps.get_normal()?.remove_all_fields();
          }
          _ => {
            self.process_sforms(ctx, dest, var_maps, stat, calc_live_vars)?;
            var_maps.assert_is_normal()?; // the left side of an assignment can't be a boolean expression
            self.process_sforms(ctx, right, var_maps, stat, calc_live_vars)?;
            var_maps.to_normal();
          }
        }
        Ok(())
      }
      ExprKind::Field(f) => {
        if let Some(i) = f.instance {
          self.process_sforms(ctx, i, var_maps, stat, calc_live_vars)?;
        }
        let normal = var_maps.get_normal()?;
        self.field_read(expr, normal)
      }
      ExprKind::Function(f) => {
        let func_type = f.func_type;
        let operands = SmallVec::<[ExprId; 3]>::from_slice(&f.lst_operands);
        self.process_function_sforms(ctx, func_type, &operands, var_maps, stat, calc_live_vars)
      }
      // EXPRENT_IF is a wrapper for the head exprent of an if statement.
      // Therefore, the map needs to stay split, unlike with most other exprents.
      ExprKind::If(i) => {
        let condition = i.condition;
        self.process_sforms(ctx, condition, var_maps, stat, calc_live_vars)
      }
      ExprKind::Var(v) => {
        let pair = v.var_version_pair();
        self.read_var(ctx, expr, pair, stat, var_maps.get_normal()?, calc_live_vars)
      }
      ExprKind::Const(_) | ExprKind::Switch(_) => Ok(()),
      kind => {
        let clear_fields = match kind {
          ExprKind::Invocation(_) => true,
          ExprKind::New(n) => n.new_type.type_ == CodeType::Object,
          _ => false,
        };
        let mut children = ops::ExprList::new();
        ops::push_kind_children(ctx, kind, &mut children)?;
        self.process_children(ctx, &children, var_maps, stat, calc_live_vars)?;
        if self.track_field_vars && clear_fields {
          var_maps.get_normal()?.remove_all_fields();
        }
        Ok(())
      }
    }
  }

  fn process_children(&mut self, ctx: &mut Ctx, children: &[ExprId], var_maps: &mut VarMapHolder, stat: Option<StatId>, calc_live_vars: bool) -> Result<()> {
    for &ex in children {
      self.process_sforms(ctx, ex, var_maps, stat, calc_live_vars)?;
      var_maps.to_normal();
    }
    Ok(())
  }

  fn process_function_sforms(
    &mut self,
    ctx: &mut Ctx,
    func_type: FunctionType,
    operands: &[ExprId],
    var_maps: &mut VarMapHolder,
    stat: Option<StatId>,
    calc_live_vars: bool,
  ) -> Result<()> {
    let op = |i: usize| -> Result<ExprId> { operands.get(i).copied().ok_or_else(|| DecompError::index(format!("Index {} out of bounds", i))) };
    match func_type {
      FunctionType::Ternary => {
        // `a ? b : c`; Java language spec: 16.1.5.
        self.process_sforms(ctx, op(0)?, var_maps, stat, calc_live_vars)?;

        let mut b_var_maps = VarMapHolder::of_normal(var_maps.get_if_true());
        self.process_sforms(ctx, op(1)?, &mut b_var_maps, stat, calc_live_vars)?;

        // reuse the varMaps for the false branch.
        if let Some(f) = var_maps.take_if_false() {
          var_maps.set_normal(f);
        }
        self.process_sforms(ctx, op(2)?, var_maps, stat, calc_live_vars)?;

        if b_var_maps.is_normal() && var_maps.is_normal() {
          let b = b_var_maps.get_normal()?.clone();
          var_maps.merge_normal(&b)?;
        } else if !var_maps.is_normal() {
          // b and c are boolean expression and at least c had an assignment.
          var_maps.merge_if_true(b_var_maps.get_if_true());
          var_maps.merge_if_false(b_var_maps.get_if_false());
        } else {
          // b and c are boolean expression and at b had an assignment.
          let normal = var_maps.get_normal()?.clone();
          b_var_maps.merge_if_true(&normal);
          b_var_maps.merge_if_false(&normal);
          var_maps.set(b_var_maps); // move over the maps.
        }
        Ok(())
      }
      FunctionType::BooleanAnd => {
        // `a && b`; Java language spec: 16.1.2.
        self.process_sforms(ctx, op(0)?, var_maps, stat, calc_live_vars)?;

        var_maps.make_fully_mutable();
        let if_false = var_maps.take_if_false().unwrap_or_default();

        self.process_sforms(ctx, op(1)?, var_maps, stat, calc_live_vars)?;
        var_maps.merge_if_false(&if_false);
        Ok(())
      }
      FunctionType::BooleanOr => {
        // `a || b`; Java language spec: 16.1.3.
        self.process_sforms(ctx, op(0)?, var_maps, stat, calc_live_vars)?;

        var_maps.make_fully_mutable();
        var_maps.swap();
        let if_true = var_maps.take_if_false().unwrap_or_default();

        self.process_sforms(ctx, op(1)?, var_maps, stat, calc_live_vars)?;
        var_maps.merge_if_true(&if_true);
        Ok(())
      }
      FunctionType::BoolNot => {
        // `!a`; Java language spec: 16.1.4.
        self.process_sforms(ctx, op(0)?, var_maps, stat, calc_live_vars)?;
        var_maps.swap();
        Ok(())
      }
      FunctionType::Instanceof => {
        // `a instanceof B`: pattern matching instanceof creates a new variable when true.
        self.process_sforms(ctx, op(0)?, var_maps, stat, calc_live_vars)?;
        var_maps.to_normal();

        if operands.len() == 3 {
          // pattern matching `a instanceof B b`
          var_maps.make_fully_mutable();
          for var in pattern::get_pattern_vars(ctx, op(2)?)? {
            let if_true = var_maps.get_if_true_mut();
            self.update_var_exprent(ctx, var, stat, if_true, calc_live_vars)?;
          }
        }
        Ok(())
      }
      FunctionType::Imm | FunctionType::Mmi | FunctionType::Ipp | FunctionType::Ppi => {
        // process the var/field/array access; Note that ++ and -- are both reads and writes.
        let target = op(0)?;
        self.process_sforms(ctx, target, var_maps, stat, calc_live_vars)?;

        match &ctx.e(target)?.kind {
          ExprKind::Var(_) => {
            let pair = var_pair(ctx, target)?;
            let phantom_pair = self.get_or_create_phantom(pair)?;
            // Can't have ++ or -- on a boolean expression.
            var_maps.get_normal()?.set_current_var(phantom_pair.var, phantom_pair.version);
          }
          ExprKind::Field(_) => {
            // assignment to a field resets all fields.
            var_maps.get_normal()?.remove_all_fields();
          }
          _ => {}
        }
        Ok(())
      }
      _ => self.process_children(ctx, operands, var_maps, stat, calc_live_vars),
    }
  }
}

fn var_pair(ctx: &Ctx, var: ExprId) -> Result<VarVersionPair> {
  let v = ctx.e(var)?.as_var().ok_or_else(|| DecompError::class_cast("not a VarExprent"))?;
  Ok(v.var_version_pair())
}

fn set_version(ctx: &mut Ctx, var: ExprId, version: i32) -> Result<()> {
  let v = ctx.em(var)?.as_var_mut().ok_or_else(|| DecompError::class_cast("not a VarExprent"))?;
  v.version = version;
  Ok(())
}

/// `getFirstProtectedRange(stat)`
pub fn get_first_protected_range(ctx: &Ctx, stat: StatId) -> Result<Option<StatId>> {
  let mut stat = stat;
  let mut guard = 0usize;
  loop {
    let parent = match ctx.s(stat)?.parent {
      None => return Ok(None),
      Some(p) => p,
    };

    let ps = ctx.s(parent)?;
    match &ps.kind {
      StatKind::CatchAll(_) | StatKind::TryCatch(_) => {
        if ps.first == Some(stat) {
          return Ok(Some(parent));
        }
      }
      StatKind::Synchronized(d)
        if d.body == Some(stat) => {
          return Ok(Some(parent));
        }
      _ => {}
    }

    stat = parent;
    guard += 1;
    if guard > ctx.arena.stats.len() + 1 {
      return Err(DecompError::illegal_state("cyclic statement tree"));
    }
  }
}

/// Variable maps by node key (`HashMap<String, SFormsFastMapDirect>` keyed by node ids in Java).
#[derive(Default)]
struct NodeMaps(Vec<Option<VarMap>>);

impl NodeMaps {
  fn get(&self, key: u32) -> Option<&VarMap> {
    self.0.get(key as usize).and_then(|m| m.as_ref())
  }

  fn reserve(&mut self, keys: usize) {
    self.0.reserve(keys.saturating_sub(self.0.len()));
  }

  fn insert(&mut self, key: u32, map: VarMap) {
    let index = key as usize;
    if self.0.len() <= index {
      self.0.resize(index + 1, None);
    }
    if let Some(slot) = self.0.get_mut(index) {
      *slot = Some(map);
    }
  }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Sweep {
  Full,
  Changed,
  Live,
}

/// Set of node keys (`HashSet<String>` of node ids in Java).
struct KeySet {
  present: Vec<bool>,
  count: usize,
}

impl KeySet {
  /// An empty set of the keys below `capacity`, in the given (reused) buffer.
  fn with_buffer(mut present: Vec<bool>, capacity: usize) -> Self {
    present.clear();
    present.resize(capacity, false);
    KeySet { present, count: 0 }
  }

  fn into_buffer(self) -> Vec<bool> {
    self.present
  }

  fn insert(&mut self, key: u32) {
    let index = key as usize;
    if self.present.len() <= index {
      self.present.resize(index + 1, false);
    }
    if let Some(slot) = self.present.get_mut(index) {
      if !*slot {
        *slot = true;
        self.count += 1;
      }
    }
  }

  fn remove(&mut self, key: u32) -> bool {
    if let Some(slot) = self.present.get_mut(key as usize) {
      if *slot {
        *slot = false;
        self.count -= 1;
        return true;
      }
    }
    false
  }

  fn is_empty(&self) -> bool {
    self.count == 0
  }
}

#[cfg(test)]
#[path = "../../../../tests/sforms/incremental.rs"]
mod tests;
