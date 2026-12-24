//! Enumerations used by expressions (`Exprent.Type`, `FunctionExprent.FunctionType`,
//! `IfExprent.Type`, ...).

use crate::structs::gen::var_type::*;

/// `Exprent.Type`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ExprType {
  Annotation,
  Array,
  Assert,
  Assignment,
  Const,
  Exit,
  Field,
  Function,
  If,
  Invocation,
  Monitor,
  New,
  Pattern,
  Switch,
  SwitchHead,
  Var,
  Yield,
  Other,
}

/// `FunctionExprent.FunctionType` (declaration order matters: ordinals are compared).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum FunctionType {
  Add,
  Sub,
  Mul,
  Div,
  And,
  Or,
  Xor,
  Rem,
  Shl,
  Shr,
  Ushr,
  BitNot,
  BoolNot,
  Neg,
  I2L,
  I2F,
  I2D,
  L2I,
  L2F,
  L2D,
  F2I,
  F2L,
  F2D,
  D2I,
  D2L,
  D2F,
  I2B,
  I2C,
  I2S,
  Cast,
  Instanceof,
  ArrayLength,
  Imm,
  Mmi,
  Ipp,
  Ppi,
  Ternary,
  Lcmp,
  Fcmpl,
  Fcmpg,
  Dcmpl,
  Dcmpg,
  Eq,
  Ne,
  Lt,
  Ge,
  Gt,
  Le,
  BooleanAnd,
  BooleanOr,
  StrConcat,
  Other,
}

impl FunctionType {
  pub const ALL: [FunctionType; 52] = [
    FunctionType::Add,
    FunctionType::Sub,
    FunctionType::Mul,
    FunctionType::Div,
    FunctionType::And,
    FunctionType::Or,
    FunctionType::Xor,
    FunctionType::Rem,
    FunctionType::Shl,
    FunctionType::Shr,
    FunctionType::Ushr,
    FunctionType::BitNot,
    FunctionType::BoolNot,
    FunctionType::Neg,
    FunctionType::I2L,
    FunctionType::I2F,
    FunctionType::I2D,
    FunctionType::L2I,
    FunctionType::L2F,
    FunctionType::L2D,
    FunctionType::F2I,
    FunctionType::F2L,
    FunctionType::F2D,
    FunctionType::D2I,
    FunctionType::D2L,
    FunctionType::D2F,
    FunctionType::I2B,
    FunctionType::I2C,
    FunctionType::I2S,
    FunctionType::Cast,
    FunctionType::Instanceof,
    FunctionType::ArrayLength,
    FunctionType::Imm,
    FunctionType::Mmi,
    FunctionType::Ipp,
    FunctionType::Ppi,
    FunctionType::Ternary,
    FunctionType::Lcmp,
    FunctionType::Fcmpl,
    FunctionType::Fcmpg,
    FunctionType::Dcmpl,
    FunctionType::Dcmpg,
    FunctionType::Eq,
    FunctionType::Ne,
    FunctionType::Lt,
    FunctionType::Ge,
    FunctionType::Gt,
    FunctionType::Le,
    FunctionType::BooleanAnd,
    FunctionType::BooleanOr,
    FunctionType::StrConcat,
    FunctionType::Other,
  ];

  pub fn ordinal(self) -> usize {
    self as usize
  }

  pub fn from_ordinal(ordinal: usize) -> Option<FunctionType> {
    Self::ALL.get(ordinal).copied()
  }

  /// (arity, operator, precedence, castType, type)
  fn props(self) -> (i32, Option<&'static str>, i32, Option<VarType>, Option<VarType>) {
    use FunctionType::*;
    match self {
      Add => (2, Some("+"), 3, None, None),
      Sub => (2, Some("-"), 3, None, None),
      Mul => (2, Some("*"), 2, None, None),
      Div => (2, Some("/"), 2, None, None),
      And => (2, Some("&"), 7, None, None),
      Or => (2, Some("|"), 9, None, None),
      Xor => (2, Some("^"), 8, None, None),
      Rem => (2, Some("%"), 2, None, None),
      Shl => (2, Some("<<"), 4, None, None),
      Shr => (2, Some(">>"), 4, None, None),
      Ushr => (2, Some(">>>"), 4, None, None),
      BitNot => (1, Some("~"), 1, None, None),
      BoolNot => (1, Some("!"), 1, None, Some(VARTYPE_BOOLEAN)),
      Neg => (1, Some("-"), 1, None, None),
      I2L => (1, None, 1, Some(VARTYPE_LONG), Some(VARTYPE_LONG)),
      I2F => (1, None, 1, Some(VARTYPE_FLOAT), Some(VARTYPE_FLOAT)),
      I2D => (1, None, 1, Some(VARTYPE_DOUBLE), Some(VARTYPE_DOUBLE)),
      L2I => (1, None, 1, Some(VARTYPE_INT), Some(VARTYPE_INT)),
      L2F => (1, None, 1, Some(VARTYPE_FLOAT), Some(VARTYPE_FLOAT)),
      L2D => (1, None, 1, Some(VARTYPE_DOUBLE), Some(VARTYPE_DOUBLE)),
      F2I => (1, None, 1, Some(VARTYPE_INT), Some(VARTYPE_INT)),
      F2L => (1, None, 1, Some(VARTYPE_LONG), Some(VARTYPE_LONG)),
      F2D => (1, None, 1, Some(VARTYPE_DOUBLE), Some(VARTYPE_DOUBLE)),
      D2I => (1, None, 1, Some(VARTYPE_INT), Some(VARTYPE_INT)),
      D2L => (1, None, 1, Some(VARTYPE_LONG), Some(VARTYPE_LONG)),
      D2F => (1, None, 1, Some(VARTYPE_FLOAT), Some(VARTYPE_FLOAT)),
      I2B => (1, None, 1, Some(VARTYPE_BYTE), Some(VARTYPE_BYTE)),
      I2C => (1, None, 1, Some(VARTYPE_CHAR), Some(VARTYPE_CHAR)),
      I2S => (1, None, 1, Some(VARTYPE_SHORT), Some(VARTYPE_SHORT)),
      Cast => (2, None, 1, None, None),
      Instanceof => (2, Some("instanceof"), 6, None, Some(VARTYPE_BOOLEAN)),
      ArrayLength => (1, None, 0, None, Some(VARTYPE_INT)),
      Imm => (1, Some("--"), 1, None, None),
      Mmi => (1, Some("--"), 1, None, None),
      Ipp => (1, Some("++"), 1, None, None),
      Ppi => (1, Some("++"), 1, None, None),
      Ternary => (3, None, 12, None, None),
      Lcmp => (2, Some("__lcmp__"), -1, None, Some(VARTYPE_BOOLEAN)),
      Fcmpl => (2, Some("__fcmpl__"), -1, None, Some(VARTYPE_BOOLEAN)),
      Fcmpg => (2, Some("__fcmpg__"), -1, None, Some(VARTYPE_BOOLEAN)),
      Dcmpl => (2, Some("__dcmpl__"), -1, None, Some(VARTYPE_BOOLEAN)),
      Dcmpg => (2, Some("__dcmpg__"), -1, None, Some(VARTYPE_BOOLEAN)),
      Eq => (2, Some("=="), 6, None, Some(VARTYPE_BOOLEAN)),
      Ne => (2, Some("!="), 6, None, Some(VARTYPE_BOOLEAN)),
      Lt => (2, Some("<"), 5, None, Some(VARTYPE_BOOLEAN)),
      Ge => (2, Some(">="), 5, None, Some(VARTYPE_BOOLEAN)),
      Gt => (2, Some(">"), 5, None, Some(VARTYPE_BOOLEAN)),
      Le => (2, Some("<="), 5, None, Some(VARTYPE_BOOLEAN)),
      BooleanAnd => (2, Some("&&"), 10, None, Some(VARTYPE_BOOLEAN)),
      BooleanOr => (2, Some("||"), 11, None, Some(VARTYPE_BOOLEAN)),
      StrConcat => (2, Some("+"), 3, None, Some(VARTYPE_STRING)),
      Other => (0, Some("??????"), 999, None, None),
    }
  }

  pub fn arity(self) -> i32 {
    self.props().0
  }

  /// The operator string (`"null"` operators are rendered as empty).
  pub fn operator(self) -> &'static str {
    self.props().1.unwrap_or("")
  }

  pub fn has_operator(self) -> bool {
    self.props().1.is_some()
  }

  pub fn precedence(self) -> i32 {
    self.props().2
  }

  pub fn cast_type(self) -> Option<VarType> {
    self.props().3
  }

  /// The static result type, if any.
  pub fn static_type(self) -> Option<VarType> {
    self.props().4
  }

  pub fn is_arithmetic_binary_operation(self) -> bool {
    self <= FunctionType::Ushr
  }

  pub fn is_mm(self) -> bool {
    self == FunctionType::Mmi || self == FunctionType::Imm
  }

  pub fn is_pp(self) -> bool {
    self == FunctionType::Ppi || self == FunctionType::Ipp
  }

  pub fn is_ppmm(self) -> bool {
    self.is_pp() || self.is_mm()
  }

  pub fn is_postfix_ppmm(self) -> bool {
    self == FunctionType::Imm || self == FunctionType::Ipp
  }

  /// `FunctionExprent.ASSOCIATIVITY`
  pub fn is_associative(self) -> bool {
    matches!(
      self,
      FunctionType::Add
        | FunctionType::Mul
        | FunctionType::And
        | FunctionType::Or
        | FunctionType::Xor
        | FunctionType::BooleanAnd
        | FunctionType::BooleanOr
        | FunctionType::StrConcat
    )
  }
}

/// `IfExprent.Type` (pairs of inverse conditions are adjacent).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum IfType {
  Eq,
  Ne,
  Lt,
  Ge,
  Gt,
  Le,
  Null,
  NonNull,
  IcmpEq,
  IcmpNe,
  IcmpLt,
  IcmpGe,
  IcmpGt,
  IcmpLe,
  AcmpEq,
  AcmpNe,
  Value,
}

impl IfType {
  const VALUES: [IfType; 17] = [
    IfType::Eq,
    IfType::Ne,
    IfType::Lt,
    IfType::Ge,
    IfType::Gt,
    IfType::Le,
    IfType::Null,
    IfType::NonNull,
    IfType::IcmpEq,
    IfType::IcmpNe,
    IfType::IcmpLt,
    IfType::IcmpGe,
    IfType::IcmpGt,
    IfType::IcmpLe,
    IfType::AcmpEq,
    IfType::AcmpNe,
    IfType::Value,
  ];

  pub fn from_ordinal(o: usize) -> Option<IfType> {
    Self::VALUES.get(o).copied()
  }

  pub fn function_type(self) -> Option<FunctionType> {
    use IfType::*;
    match self {
      Eq | Null | IcmpEq | AcmpEq => Some(FunctionType::Eq),
      Ne | NonNull | IcmpNe | AcmpNe => Some(FunctionType::Ne),
      Lt | IcmpLt => Some(FunctionType::Lt),
      Ge | IcmpGe => Some(FunctionType::Ge),
      Gt | IcmpGt => Some(FunctionType::Gt),
      Le | IcmpLe => Some(FunctionType::Le),
      Value => None,
    }
  }

  /// `getNegative()`; `None` for `VALUE`.
  pub fn get_negative(self) -> Option<IfType> {
    if self == IfType::Value {
      return None;
    }
    Self::from_ordinal((self as usize) ^ 1)
  }
}

/// `ExitExprent.Type`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExitType {
  Return,
  Throw,
}

/// `MonitorExprent.Type`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MonitorType {
  Enter,
  Exit,
}

/// `InvocationExprent.InvocationType`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InvocationType {
  Special,
  Virtual,
  Static,
  Interface,
  Dynamic,
  ConstantDynamic,
}

/// `InvocationExprent.Type`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InvFuncType {
  General,
  Init,
  Clinit,
}

/// `AnnotationExprent.Type`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AnnotationType {
  Normal,
  Marker,
  SingleElement,
}

pub const MULTIPLE_USES: i32 = 1;
pub const SIDE_EFFECTS_FREE: i32 = 2;
pub const BOTH_FLAGS: i32 = 3;
