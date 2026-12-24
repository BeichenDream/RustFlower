//! Expressions (port of `org.jetbrains.java.decompiler.modules.decompiler.exps`).
//!
//! Every expression is an [`Exprent`] stored in the [`crate::ir::Arena`]; child
//! expressions are referenced by [`ExprId`]. The per-kind behaviour of the Java class
//! hierarchy lives in the submodules.

pub mod types;
pub mod ops;
pub mod constructors;
pub mod var;
pub mod switch_head;
pub mod pattern;
pub mod if_;
pub mod expr_type;
pub mod expr_util;
pub mod ext;
pub mod inferred;
pub mod helpers;
pub mod invocation_java;
pub mod to_java;
pub mod function_java;
pub mod new_java;

use std::sync::Arc;

use crate::ir::{ExprId, MdId, StatId, VarProcId};
use crate::structs::attr::LocalVariable;
use crate::structs::consts::{ConstValue, LinkConstant, PooledConstant};
use crate::structs::gen::descriptor::{FieldDescriptor, MethodDescriptor};
use crate::structs::gen::var_type::VarType;
use crate::structs::struct_class::{StructClass, StructMethod};
use crate::util::OffsetSet;

pub use types::*;

/// An expression node.
#[derive(Debug, Clone)]
pub struct Exprent {
  /// Offsets of the bytecode instructions decompiled to this expression.
  pub bytecode: Option<OffsetSet>,
  pub kind: ExprKind,
  /// The language specific subclass of the expression (see [`ext`]).
  pub ext: Option<ext::ExprExtRef>,
}

#[derive(Debug, Clone)]
pub enum ExprKind {
  Annotation(Box<AnnotationExprent>),
  Array(ArrayExprent),
  Assert(AssertExprent),
  Assignment(AssignmentExprent),
  Const(ConstExprent),
  Exit(ExitExprent),
  Field(FieldExprent),
  Function(FunctionExprent),
  If(IfExprent),
  Invocation(Box<InvocationExprent>),
  Monitor(MonitorExprent),
  New(Box<NewExprent>),
  Pattern(Box<PatternExprent>),
  Switch(SwitchExprent),
  SwitchHead(SwitchHeadExprent),
  // inline: variables are the most common expressions (a box would cost an allocation each)
  Var(VarExprent),
  Yield(YieldExprent),
}

impl Exprent {
  pub fn new(kind: ExprKind) -> Self {
    Exprent { bytecode: None, kind, ext: None }
  }

  /// `exprent.type`
  pub fn type_(&self) -> ExprType {
    match &self.kind {
      ExprKind::Annotation(_) => ExprType::Annotation,
      ExprKind::Array(_) => ExprType::Array,
      ExprKind::Assert(_) => ExprType::Assert,
      ExprKind::Assignment(_) => ExprType::Assignment,
      ExprKind::Const(_) => ExprType::Const,
      ExprKind::Exit(_) => ExprType::Exit,
      ExprKind::Field(_) => ExprType::Field,
      ExprKind::Function(_) => ExprType::Function,
      ExprKind::If(_) => ExprType::If,
      ExprKind::Invocation(_) => ExprType::Invocation,
      ExprKind::Monitor(_) => ExprType::Monitor,
      ExprKind::New(_) => ExprType::New,
      ExprKind::Pattern(_) => ExprType::Pattern,
      ExprKind::Switch(_) => ExprType::Switch,
      ExprKind::SwitchHead(_) => ExprType::SwitchHead,
      ExprKind::Var(_) => ExprType::Var,
      ExprKind::Yield(_) => ExprType::Yield,
    }
  }

  /// `addBytecodeOffsets(offsets)`
  pub fn add_bytecode_offsets(&mut self, offsets: Option<&OffsetSet>) {
    if let Some(o) = offsets {
      let b = self.bytecode.get_or_insert_with(OffsetSet::new);
      b.extend(o.iter().copied());
    }
  }

  pub fn as_var(&self) -> Option<&VarExprent> {
    match &self.kind {
      ExprKind::Var(v) => Some(v),
      _ => None,
    }
  }

  pub fn as_var_mut(&mut self) -> Option<&mut VarExprent> {
    match &mut self.kind {
      ExprKind::Var(v) => Some(v),
      _ => None,
    }
  }

  pub fn as_const(&self) -> Option<&ConstExprent> {
    match &self.kind {
      ExprKind::Const(c) => Some(c),
      _ => None,
    }
  }

  pub fn as_const_mut(&mut self) -> Option<&mut ConstExprent> {
    match &mut self.kind {
      ExprKind::Const(c) => Some(c),
      _ => None,
    }
  }

  pub fn as_function(&self) -> Option<&FunctionExprent> {
    match &self.kind {
      ExprKind::Function(f) => Some(f),
      _ => None,
    }
  }

  pub fn as_function_mut(&mut self) -> Option<&mut FunctionExprent> {
    match &mut self.kind {
      ExprKind::Function(f) => Some(f),
      _ => None,
    }
  }

  pub fn as_assignment(&self) -> Option<&AssignmentExprent> {
    match &self.kind {
      ExprKind::Assignment(a) => Some(a),
      _ => None,
    }
  }

  pub fn as_assignment_mut(&mut self) -> Option<&mut AssignmentExprent> {
    match &mut self.kind {
      ExprKind::Assignment(a) => Some(a),
      _ => None,
    }
  }

  pub fn as_invocation(&self) -> Option<&InvocationExprent> {
    match &self.kind {
      ExprKind::Invocation(i) => Some(i),
      _ => None,
    }
  }

  pub fn as_invocation_mut(&mut self) -> Option<&mut InvocationExprent> {
    match &mut self.kind {
      ExprKind::Invocation(i) => Some(i),
      _ => None,
    }
  }

  pub fn as_new(&self) -> Option<&NewExprent> {
    match &self.kind {
      ExprKind::New(n) => Some(n),
      _ => None,
    }
  }

  pub fn as_new_mut(&mut self) -> Option<&mut NewExprent> {
    match &mut self.kind {
      ExprKind::New(n) => Some(n),
      _ => None,
    }
  }

  pub fn as_field(&self) -> Option<&FieldExprent> {
    match &self.kind {
      ExprKind::Field(f) => Some(f),
      _ => None,
    }
  }

  pub fn as_field_mut(&mut self) -> Option<&mut FieldExprent> {
    match &mut self.kind {
      ExprKind::Field(f) => Some(f),
      _ => None,
    }
  }

  pub fn as_exit(&self) -> Option<&ExitExprent> {
    match &self.kind {
      ExprKind::Exit(e) => Some(e),
      _ => None,
    }
  }

  pub fn as_exit_mut(&mut self) -> Option<&mut ExitExprent> {
    match &mut self.kind {
      ExprKind::Exit(e) => Some(e),
      _ => None,
    }
  }

  pub fn as_if(&self) -> Option<&IfExprent> {
    match &self.kind {
      ExprKind::If(e) => Some(e),
      _ => None,
    }
  }

  pub fn as_if_mut(&mut self) -> Option<&mut IfExprent> {
    match &mut self.kind {
      ExprKind::If(e) => Some(e),
      _ => None,
    }
  }

  pub fn as_array(&self) -> Option<&ArrayExprent> {
    match &self.kind {
      ExprKind::Array(e) => Some(e),
      _ => None,
    }
  }

  pub fn as_monitor(&self) -> Option<&MonitorExprent> {
    match &self.kind {
      ExprKind::Monitor(e) => Some(e),
      _ => None,
    }
  }

  pub fn as_monitor_mut(&mut self) -> Option<&mut MonitorExprent> {
    match &mut self.kind {
      ExprKind::Monitor(e) => Some(e),
      _ => None,
    }
  }

  pub fn as_switch_head(&self) -> Option<&SwitchHeadExprent> {
    match &self.kind {
      ExprKind::SwitchHead(e) => Some(e),
      _ => None,
    }
  }

  pub fn as_switch_head_mut(&mut self) -> Option<&mut SwitchHeadExprent> {
    match &mut self.kind {
      ExprKind::SwitchHead(e) => Some(e),
      _ => None,
    }
  }

  pub fn as_switch(&self) -> Option<&SwitchExprent> {
    match &self.kind {
      ExprKind::Switch(e) => Some(e),
      _ => None,
    }
  }

  pub fn as_switch_mut(&mut self) -> Option<&mut SwitchExprent> {
    match &mut self.kind {
      ExprKind::Switch(e) => Some(e),
      _ => None,
    }
  }

  pub fn as_yield(&self) -> Option<&YieldExprent> {
    match &self.kind {
      ExprKind::Yield(e) => Some(e),
      _ => None,
    }
  }

  pub fn as_pattern(&self) -> Option<&PatternExprent> {
    match &self.kind {
      ExprKind::Pattern(e) => Some(e),
      _ => None,
    }
  }

  pub fn as_pattern_mut(&mut self) -> Option<&mut PatternExprent> {
    match &mut self.kind {
      ExprKind::Pattern(e) => Some(e),
      _ => None,
    }
  }

  pub fn as_annotation(&self) -> Option<&AnnotationExprent> {
    match &self.kind {
      ExprKind::Annotation(e) => Some(e),
      _ => None,
    }
  }

  pub fn as_annotation_mut(&mut self) -> Option<&mut AnnotationExprent> {
    match &mut self.kind {
      ExprKind::Annotation(e) => Some(e),
      _ => None,
    }
  }

  pub fn as_assert(&self) -> Option<&AssertExprent> {
    match &self.kind {
      ExprKind::Assert(e) => Some(e),
      _ => None,
    }
  }

  pub fn is_var(&self) -> bool {
    matches!(self.kind, ExprKind::Var(_))
  }

  pub fn is_const(&self) -> bool {
    matches!(self.kind, ExprKind::Const(_))
  }

  /// `instanceof FunctionExprent && getFuncType() == t`
  pub fn is_function_type(&self, t: FunctionType) -> bool {
    matches!(&self.kind, ExprKind::Function(f) if f.func_type == t)
  }
}

/// `AnnotationExprent`
#[derive(Debug, Clone)]
pub struct AnnotationExprent {
  pub class_name: String,
  pub par_names: Vec<String>,
  pub par_values: Vec<ExprId>,
  pub did_write_already: bool,
}

impl AnnotationExprent {
  pub fn annotation_type(&self) -> AnnotationType {
    if self.par_names.is_empty() {
      AnnotationType::Marker
    } else if self.par_names.len() == 1 && self.par_names.first().map(|s| s.as_str()) == Some("value") {
      AnnotationType::SingleElement
    } else {
      AnnotationType::Normal
    }
  }
}

/// `ArrayExprent`
#[derive(Debug, Clone)]
pub struct ArrayExprent {
  pub array: ExprId,
  pub index: ExprId,
  pub hard_type: VarType,
}

/// `AssertExprent`; a `None` first parameter stands for `false`.
#[derive(Debug, Clone)]
pub struct AssertExprent {
  pub parameters: Vec<Option<ExprId>>,
}

/// `AssignmentExprent`
#[derive(Debug, Clone)]
pub struct AssignmentExprent {
  pub left: ExprId,
  pub right: ExprId,
  /// The type of compound assignment (`+=`, ...), `None` for plain `=`.
  pub cond_type: Option<FunctionType>,
}

/// `ConstExprent`
#[derive(Debug, Clone)]
pub struct ConstExprent {
  pub const_type: VarType,
  pub value: ConstValue,
  pub bool_permitted: bool,
  pub was_condy: bool,
}

impl ConstExprent {
  pub fn is_null(&self) -> bool {
    self.const_type.type_ == crate::structs::gen::var_type::CodeType::Null
  }

  /// `getIntValue()`
  pub fn int_value(&self) -> crate::error::Result<i32> {
    match &self.value {
      ConstValue::Int(i) => Ok(*i),
      other => Err(crate::error::DecompError::class_cast(format!("constant {:?} is not an Integer", other))),
    }
  }
}

/// `ExitExprent`
#[derive(Debug, Clone)]
pub struct ExitExprent {
  pub exit_type: ExitType,
  pub value: Option<ExprId>,
  pub ret_type: VarType,
  /// Shared method descriptor (the Java object is shared between all returns of a method).
  pub method_descriptor: Option<MdId>,
}

/// `FieldExprent`
#[derive(Debug, Clone)]
pub struct FieldExprent {
  pub name: arcstr::ArcStr,
  pub classname: arcstr::ArcStr,
  pub is_static: bool,
  pub instance: Option<ExprId>,
  pub descriptor: FieldDescriptor,
  pub force_qualified: bool,
  pub is_qualifier: bool,
  pub was_condy: bool,
}

/// `FunctionExprent`
#[derive(Debug, Clone)]
pub struct FunctionExprent {
  pub func_type: FunctionType,
  pub implicit_type: Option<VarType>,
  pub lst_operands: Vec<ExprId>,
  pub needs_cast: bool,
  pub disable_newline_group_creation: bool,
}

impl FunctionExprent {
  pub fn operand(&self, i: usize) -> crate::error::Result<ExprId> {
    self.lst_operands.get(i).copied().ok_or_else(|| {
      crate::error::DecompError::index(format!("Index {} out of bounds for length {}", i, self.lst_operands.len()))
    })
  }
}

/// `IfExprent`
#[derive(Debug, Clone)]
pub struct IfExprent {
  pub condition: ExprId,
}

/// `InvocationExprent.BoxState`
#[derive(Debug, Clone, Default)]
pub struct BoxState {
  pub force_boxing: bool,
  pub force_unboxing: bool,
  pub keep_cast: bool,
}

/// `InvocationExprent`
#[derive(Debug, Clone)]
pub struct InvocationExprent {
  pub name: arcstr::ArcStr,
  pub classname: arcstr::ArcStr,
  pub is_static: bool,
  pub can_ignore_boxing: bool,
  pub functype: InvFuncType,
  pub instance: Option<ExprId>,
  /// Cached resolved method (`desc`): owner class and method.
  pub desc: Option<(Arc<StructClass>, Arc<StructMethod>)>,
  pub descriptor: MethodDescriptor,
  pub string_descriptor: arcstr::ArcStr,
  pub invoke_dynamic_class_suffix: Option<String>,
  pub invocation_type: InvocationType,
  pub lst_parameters: Vec<ExprId>,
  pub bootstrap_method: Option<Box<LinkConstant>>,
  pub bootstrap_arguments: Option<Vec<Option<PooledConstant>>>,
  pub generic_args: Vec<VarType>,
  pub remapped_inst_type: Option<Box<VarType>>,
  pub force_generic_qualification: bool,
  /// Generic variable mapping; values may be `null` (unbound wildcard).
  pub generics_map: foldhash::HashMap<VarType, Option<VarType>>,
  pub is_invocation_instance: bool,
  pub is_qualifier: bool,
  pub boxing: BoxState,
  pub is_synthetic_null_check: bool,
  pub was_lazy_condy: bool,
}

impl InvocationExprent {
  pub fn empty() -> Self {
    InvocationExprent {
      name: arcstr::ArcStr::new(),
      classname: arcstr::ArcStr::new(),
      is_static: false,
      can_ignore_boxing: true,
      functype: InvFuncType::General,
      instance: None,
      desc: None,
      descriptor: MethodDescriptor::empty(),
      string_descriptor: arcstr::ArcStr::new(),
      invoke_dynamic_class_suffix: None,
      invocation_type: InvocationType::Virtual,
      lst_parameters: Vec::new(),
      bootstrap_method: None,
      bootstrap_arguments: None,
      generic_args: Vec::new(),
      remapped_inst_type: None,
      force_generic_qualification: false,
      generics_map: <foldhash::HashMap<_, _> as foldhash::HashMapExt>::new(),
      is_invocation_instance: false,
      is_qualifier: false,
      boxing: BoxState::default(),
      is_synthetic_null_check: false,
      was_lazy_condy: false,
    }
  }

  pub fn param(&self, i: usize) -> crate::error::Result<ExprId> {
    self.lst_parameters.get(i).copied().ok_or_else(|| {
      crate::error::DecompError::index(format!("Index {} out of bounds for length {}", i, self.lst_parameters.len()))
    })
  }
}

/// `MonitorExprent`
#[derive(Debug, Clone)]
pub struct MonitorExprent {
  pub remove: bool,
  pub mon_type: MonitorType,
  pub value: ExprId,
}

/// `NewExprent`
#[derive(Debug, Clone)]
pub struct NewExprent {
  /// The constructor invocation (an `Invocation` expression).
  pub constructor: Option<ExprId>,
  pub new_type: VarType,
  pub lst_dims: Vec<ExprId>,
  pub lst_array_elements: Vec<ExprId>,
  pub direct_array_init: bool,
  pub is_var_arg_param: bool,
  pub anonymous: bool,
  pub lambda: bool,
  pub method_reference: bool,
  pub enum_const: bool,
  pub generic_args: Vec<VarType>,
  pub inferred_lambda_type: Option<VarType>,
}

/// `PatternExprent.PatternData`
#[derive(Debug, Clone)]
pub enum PatternData {
  Record(Arc<StructClass>),
}

/// `PatternExprent` (record patterns)
#[derive(Debug, Clone)]
pub struct PatternExprent {
  pub data: PatternData,
  pub var_type: VarType,
  pub exprents: Vec<ExprId>,
  pub bound_types: Vec<Option<VarType>>,
}

/// `SwitchExprent`
#[derive(Debug, Clone)]
pub struct SwitchExprent {
  pub backing: StatId,
  pub type_: VarType,
  pub fallthrough: bool,
  pub standalone: bool,
}

/// `SwitchHeadExprent`
#[derive(Debug, Clone)]
pub struct SwitchHeadExprent {
  pub value: ExprId,
  /// Own case values (used when not linked to a switch statement).
  pub case_values: Vec<Vec<Option<ExprId>>>,
  /// The Java implementation shares the case value list of the owning `SwitchStatement`;
  /// when set, the case values are read from that statement.
  pub case_values_from: Option<StatId>,
}

/// `VarExprent`
#[derive(Debug, Clone)]
pub struct VarExprent {
  pub index: i32,
  pub var_type: Option<VarType>,
  pub definition: bool,
  pub processor: Option<VarProcId>,
  pub version: i32,
  pub class_def: bool,
  pub stack: bool,
  /// The local variable table entry (shared by the copies of the variable).
  pub lvt: Option<std::sync::Arc<LocalVariable>>,
  /// The identity ([`crate::code::instruction::Instruction::uid`]) of the backing instruction. Only relevant for the first
  /// stage of decompilation (finally processing).
  pub backing: Option<u32>,
  pub is_effectively_final: bool,
  pub writing_pattern: bool,
  pub bound_type: Option<Box<VarType>>,
  pub is_intersection_type: bool,
  pub is_catch_temp_var: bool,
}

pub const STACK_BASE: i32 = 10000;
pub const VAR_NAMELESS_ENCLOSURE: &str = "<VAR_NAMELESS_ENCLOSURE>";

impl VarExprent {
  pub fn new(index: i32, var_type: Option<VarType>, processor: Option<VarProcId>) -> Self {
    VarExprent {
      index,
      var_type,
      definition: false,
      processor,
      version: 0,
      class_def: false,
      stack: false,
      lvt: None,
      backing: None,
      is_effectively_final: false,
      writing_pattern: false,
      bound_type: None,
      is_intersection_type: false,
      is_catch_temp_var: false,
    }
  }

  pub fn var_version_pair(&self) -> crate::modules::decompiler::vars::var_version_pair::VarVersionPair {
    crate::modules::decompiler::vars::var_version_pair::VarVersionPair::new(self.index, self.version)
  }
}

/// `YieldExprent`
#[derive(Debug, Clone)]
pub struct YieldExprent {
  pub content: ExprId,
  pub ret_type: VarType,
}
