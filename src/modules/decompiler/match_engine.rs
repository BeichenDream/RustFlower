//! Ports of `MatchEngine`, `MatchNode` and the `IMatchable` implementations of statements
//! and expressions: matches a statement / expression tree against a textual pattern.

use std::borrow::Cow;
use std::sync::Arc;

use foldhash::{HashMap, HashMapExt};

use crate::error::{DecompError, Result};
use crate::ir::ctx::Ctx;
use crate::ir::{ExprId, StatId};
use crate::modules::decompiler::exps::{ops, ExitType, ExprKind, ExprType, FunctionType};
use crate::modules::decompiler::stats::{StatKind, StatementType, IFTYPE_IF, IFTYPE_IFELSE};
use crate::structs::consts::ConstValue;
use crate::structs::gen::var_type::{VarType, VARTYPE_NULL, VARTYPE_STRING};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum MatchProperty {
  StatementType,
  StatementRet,
  StatementStatsize,
  StatementExprsize,
  StatementPosition,
  StatementIftype,
  ExprentType,
  ExprentRet,
  ExprentPosition,
  ExprentFunctype,
  ExprentExittype,
  ExprentConsttype,
  ExprentConstvalue,
  ExprentInvocationClass,
  ExprentInvocationSignature,
  ExprentParameter,
  ExprentVarIndex,
  ExprentName,
}

#[derive(Debug, Clone)]
enum RuleData {
  StatType(Option<StatementType>),
  Int(i32),
  Str(String),
  FuncType(Option<FunctionType>),
  ExitType(Option<ExitType>),
  ConstType(Option<VarType>),
  ExprType(Option<ExprType>),
}

#[derive(Debug, Clone)]
struct RuleValue {
  parameter: i32,
  value: RuleData,
}

impl RuleValue {
  fn str_value(&self) -> Cow<'_, str> {
    match &self.value {
      RuleData::Str(s) => Cow::Borrowed(s),
      RuleData::Int(i) => Cow::Owned(i.to_string()),
      other => Cow::Owned(format!("{:?}", other)),
    }
  }

  /// Whether the value names a variable (`$name$`). Only a string value can: the other values
  /// are numbers or start with the name of their kind.
  fn is_variable(&self) -> bool {
    match &self.value {
      RuleData::Str(s) => s.starts_with('$') && s.ends_with('$') && !s.is_empty(),
      _ => false,
    }
  }
}

const MATCHNODE_STATEMENT: i32 = 0;
const MATCHNODE_EXPRENT: i32 = 1;

#[derive(Debug, Clone)]
struct MatchNode {
  type_: i32,
  /// rules in declaration order of their properties
  rules: Vec<(MatchProperty, Vec<RuleValue>)>,
  children: Vec<usize>,
}

impl MatchNode {
  fn add_rule(&mut self, property: MatchProperty, value: RuleValue) {
    match self.rules.iter_mut().find(|(p, _)| *p == property) {
      Some((_, list)) => list.push(value),
      None => self.rules.push((property, vec![value])),
    }
  }

  fn raw_rule(&self, property: MatchProperty) -> Option<&RuleValue> {
    self.rules.iter().find(|(p, _)| *p == property).and_then(|(_, l)| l.first())
  }

  fn all_rules(&self) -> impl Iterator<Item = (MatchProperty, &RuleValue)> {
    self.rules.iter().flat_map(|(p, l)| l.iter().map(move |r| (*p, r)))
  }
}

/// A matched object (`IMatchable`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Matchable {
  Stat(StatId),
  Expr(ExprId),
}

/// A variable value captured during matching.
#[derive(Debug, Clone)]
pub enum MatchValue {
  Stat(StatId),
  Expr(ExprId),
  Str(String),
  Int(i32),
  Const(ConstValue),
}

pub struct MatchEngine {
  /// the pattern (never changes after construction: shared while matching)
  nodes: Arc<Vec<MatchNode>>,
  root: usize,
  variables: HashMap<String, MatchValue>,
}

fn stat_property(name: &str) -> Option<MatchProperty> {
  Some(match name {
    "type" => MatchProperty::StatementType,
    "ret" => MatchProperty::StatementRet,
    "position" => MatchProperty::StatementPosition,
    "statsize" => MatchProperty::StatementStatsize,
    "exprsize" => MatchProperty::StatementExprsize,
    "iftype" => MatchProperty::StatementIftype,
    _ => return None,
  })
}

fn expr_property(name: &str) -> Option<MatchProperty> {
  Some(match name {
    "type" => MatchProperty::ExprentType,
    "ret" => MatchProperty::ExprentRet,
    "position" => MatchProperty::ExprentPosition,
    "functype" => MatchProperty::ExprentFunctype,
    "exittype" => MatchProperty::ExprentExittype,
    "consttype" => MatchProperty::ExprentConsttype,
    "constvalue" => MatchProperty::ExprentConstvalue,
    "invclass" => MatchProperty::ExprentInvocationClass,
    "signature" => MatchProperty::ExprentInvocationSignature,
    "parameter" => MatchProperty::ExprentParameter,
    "index" => MatchProperty::ExprentVarIndex,
    "name" => MatchProperty::ExprentName,
    _ => return None,
  })
}

fn stat_type(name: &str) -> Option<StatementType> {
  Some(match name {
    "if" => StatementType::If,
    "do" => StatementType::Do,
    "switch" => StatementType::Switch,
    "trycatch" => StatementType::TryCatch,
    "basicblock" => StatementType::BasicBlock,
    "sequence" => StatementType::Sequence,
    _ => return None,
  })
}

fn expr_type(name: &str) -> Option<ExprType> {
  Some(match name {
    "annotation" => ExprType::Annotation,
    "array" => ExprType::Array,
    "assert" => ExprType::Assert,
    "assignment" => ExprType::Assignment,
    "constant" => ExprType::Const,
    "exit" => ExprType::Exit,
    "field" => ExprType::Field,
    "function" => ExprType::Function,
    "if" => ExprType::If,
    "invocation" => ExprType::Invocation,
    "monitor" => ExprType::Monitor,
    "new" => ExprType::New,
    "switch" => ExprType::Switch,
    "switchhead" => ExprType::SwitchHead,
    "var" => ExprType::Var,
    "yield" => ExprType::Yield,
    _ => return None,
  })
}

/// `String.lastIndexOf(' ', fromIndex)` on chars.
fn last_index_of_space(line: &[char], from: i64) -> i64 {
  let mut i = from.min(line.len() as i64 - 1);
  while i >= 0 {
    if line.get(i as usize) == Some(&' ') {
      return i;
    }
    i -= 1;
  }
  -1
}

/// Whether a position string is an integer (`-?\d+`).
fn is_int_position(s: &str) -> bool {
  let digits = s.strip_prefix('-').unwrap_or(s);
  !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())
}

impl MatchEngine {
  /// `new MatchEngine(description...)`
  pub fn new(description: &[&str]) -> Result<MatchEngine> {
    let mut nodes: Vec<MatchNode> = Vec::new();
    let mut depth: i64 = 0;
    // top of the stack is the last element
    let mut stack: Vec<usize> = Vec::new();

    for line in description {
      let mut properties: Vec<&str> = line.split_whitespace().collect();
      if properties.is_empty() {
        properties.push("");
      }

      let node_type = if properties.first() == Some(&"statement") { MATCHNODE_STATEMENT } else { MATCHNODE_EXPRENT };

      let mut match_node = MatchNode { type_: node_type, rules: Vec::new(), children: Vec::new() };
      for prop in properties.iter().skip(1) {
        let values: Vec<&str> = prop.split(':').collect();
        let key = values.first().copied().unwrap_or("");
        let property = if node_type == MATCHNODE_STATEMENT { stat_property(key) } else { expr_property(key) }
          .ok_or_else(|| DecompError::runtime("Unknown matching property"))?;

        let mut parameter = 0;
        let mut str_value = values.get(1).copied().unwrap_or("").to_string();
        if values.len() == 3 {
          parameter = values.get(1).and_then(|v| v.parse::<i32>().ok()).ok_or_else(|| DecompError::runtime("invalid match parameter"))?;
          str_value = values.get(2).copied().unwrap_or("").to_string();
        }

        let value = match property {
          MatchProperty::StatementType => RuleData::StatType(stat_type(&str_value)),
          MatchProperty::StatementStatsize | MatchProperty::StatementExprsize => {
            RuleData::Int(str_value.parse::<i32>().map_err(|_| DecompError::runtime("invalid match number"))?)
          }
          MatchProperty::StatementIftype => match str_value.as_str() {
            "if" => RuleData::Int(IFTYPE_IF),
            "ifelse" => RuleData::Int(IFTYPE_IFELSE),
            _ => RuleData::Str(String::new()),
          },
          MatchProperty::ExprentFunctype => RuleData::FuncType(match str_value.as_str() {
            "eq" => Some(FunctionType::Eq),
            "neq" => Some(FunctionType::Ne),
            "ternary" => Some(FunctionType::Ternary),
            _ => None,
          }),
          MatchProperty::ExprentExittype => RuleData::ExitType(match str_value.as_str() {
            "return" => Some(ExitType::Return),
            "throw" => Some(ExitType::Throw),
            _ => None,
          }),
          MatchProperty::ExprentConsttype => RuleData::ConstType(match str_value.as_str() {
            "null" => Some(VARTYPE_NULL),
            "string" => Some(VARTYPE_STRING),
            _ => None,
          }),
          MatchProperty::ExprentType => RuleData::ExprType(expr_type(&str_value)),
          _ => RuleData::Str(str_value),
        };

        match_node.add_rule(property, RuleValue { parameter, value });
      }

      let id = nodes.len();
      nodes.push(match_node);

      if stack.is_empty() {
        // first line, root node
        stack.push(id);
      } else {
        // return to the correct parent on the stack
        let chars: Vec<char> = line.chars().collect();
        let new_depth = last_index_of_space(&chars, depth) + 1;
        let mut i = new_depth;
        while i <= depth {
          stack.pop();
          i += 1;
        }

        // insert new node
        let parent = *stack.last().ok_or_else(|| DecompError::runtime("invalid match pattern"))?;
        if let Some(p) = nodes.get_mut(parent) {
          p.children.push(id);
        }
        stack.push(id);

        depth = new_depth;
      }
    }

    let root = *stack.first().ok_or_else(|| DecompError::runtime("empty match pattern"))?;
    Ok(MatchEngine { nodes: Arc::new(nodes), root, variables: HashMap::new() })
  }

  /// `match(object)`
  pub fn match_object(&mut self, ctx: &mut Ctx, object: Matchable) -> Result<bool> {
    self.variables.clear();
    self.match_node(ctx, self.root, object)
  }

  fn node(&self, n: usize) -> Result<&MatchNode> {
    self.nodes.get(n).ok_or_else(|| DecompError::index("match node"))
  }

  fn match_node(&mut self, ctx: &mut Ctx, node: usize, object: Matchable) -> Result<bool> {
    let _g = crate::util::depth::guard()?;
    if !self.object_match(ctx, node, object)? {
      return Ok(false);
    }

    let mut expr_index = 0usize;
    let mut stat_index = 0usize;
    for child in self.node(node)?.children.clone() {
      let is_statement = self.node(child)?.type_ == MATCHNODE_STATEMENT;
      let child_object = self.find_object(ctx, object, child, if is_statement { stat_index } else { expr_index })?;
      match child_object {
        Some(c) if self.match_node(ctx, child, c)? => {}
        _ => return Ok(false),
      }
      if is_statement {
        stat_index += 1;
      } else {
        expr_index += 1;
      }
    }
    Ok(true)
  }

  /// `checkAndSetVariableValue(name, value)`
  fn check_and_set(&mut self, ctx: &mut Ctx, name: &str, value: MatchValue) -> Result<bool> {
    match self.variables.get(name).cloned() {
      Some(old) => match (old, value) {
        (MatchValue::Stat(a), MatchValue::Stat(b)) => Ok(a == b),
        (MatchValue::Expr(a), MatchValue::Expr(b)) => ops::equals(ctx, a, b),
        (MatchValue::Str(a), MatchValue::Str(b)) => Ok(a == b),
        (MatchValue::Int(a), MatchValue::Int(b)) => Ok(a == b),
        (MatchValue::Const(a), MatchValue::Const(b)) => Ok(ops::const_value_equals(&a, &b)),
        _ => Ok(false),
      },
      None => {
        if !matches!(value, MatchValue::Const(ConstValue::None)) {
          self.variables.insert(name.to_string(), value);
        }
        Ok(true)
      }
    }
  }

  /// `getVariableValue(name)`
  pub fn get_variable_value(&self, name: &str) -> Option<&MatchValue> {
    self.variables.get(name)
  }

  fn find_object(&self, ctx: &Ctx, object: Matchable, node: usize, index: usize) -> Result<Option<Matchable>> {
    let n = self.node(node)?;
    match object {
      Matchable::Stat(stat) => {
        let s = ctx.s(stat)?;
        if n.type_ == MATCHNODE_STATEMENT && !s.stats.is_empty() {
          let position = n.raw_rule(MatchProperty::StatementPosition).map(|r| r.str_value());
          let stats = s.stats.to_vec();
          return Ok(match position {
            Some(p) => {
              if is_int_position(&p) {
                let len = stats.len() as i64;
                let i = p.parse::<i64>().unwrap_or(0);
                let idx = ((len + i) % len + len) % len;
                stats.get(idx as usize).copied().map(Matchable::Stat)
              } else {
                None
              }
            }
            None => stats.get(index).copied().map(Matchable::Stat),
          });
        } else if n.type_ == MATCHNODE_EXPRENT {
          if let Some(exprs) = &s.exprents {
            if !exprs.is_empty() {
              let position = n.raw_rule(MatchProperty::ExprentPosition).map(|r| r.str_value());
              let found = match position {
                Some(p) => {
                  if is_int_position(&p) {
                    let len = exprs.len() as i64;
                    let i = p.parse::<i64>().unwrap_or(0);
                    let idx = ((len + i) % len + len) % len;
                    exprs.get(idx as usize).copied().map(Matchable::Expr)
                  } else {
                    None
                  }
                }
                None => exprs.get(index).copied().map(Matchable::Expr),
              };
              if found.is_some() {
                return Ok(found);
              }
            }
          }
          // IfStatement: position "head"
          if let StatKind::If(d) = &s.kind {
            let position = n.raw_rule(MatchProperty::ExprentPosition).map(|r| r.str_value());
            if position.as_deref() == Some("head") {
              return Ok(d.head.map(Matchable::Expr));
            }
          }
        }
        Ok(None)
      }
      Matchable::Expr(expr) => {
        if n.type_ != MATCHNODE_EXPRENT {
          return Ok(None);
        }
        let lst = ops::get_all_exprents(ctx, expr)?;
        if lst.is_empty() {
          return Ok(None);
        }
        let position = n.raw_rule(MatchProperty::ExprentPosition).map(|r| r.str_value());
        Ok(match position {
          Some(p) => {
            if is_int_position(&p) {
              let len = lst.len() as i64;
              let i = p.parse::<i64>().unwrap_or(0);
              let idx = ((len + i) % len + len) % len;
              lst.get(idx as usize).copied().map(Matchable::Expr)
            } else {
              None
            }
          }
          None => lst.get(index).copied().map(Matchable::Expr),
        })
      }
    }
  }

  fn object_match(&mut self, ctx: &mut Ctx, node: usize, object: Matchable) -> Result<bool> {
    let nodes = Arc::clone(&self.nodes);
    let n = nodes.get(node).ok_or_else(|| DecompError::index("match node"))?;
    match object {
      Matchable::Stat(stat) => {
        if n.type_ != MATCHNODE_STATEMENT {
          return Ok(false);
        }
        for (key, value) in n.all_rules() {
          let s = ctx.s(stat)?;
          match key {
            MatchProperty::StatementType => {
              if let RuleData::StatType(t) = &value.value {
                if Some(s.type_) != *t {
                  return Ok(false);
                }
              }
            }
            MatchProperty::StatementStatsize => {
              if let RuleData::Int(sz) = value.value {
                if s.stats.len() as i32 != sz {
                  return Ok(false);
                }
              }
            }
            MatchProperty::StatementExprsize => {
              if let RuleData::Int(exprsize) = value.value {
                if exprsize == -1 {
                  if s.exprents.is_some() {
                    return Ok(false);
                  }
                } else if s.exprents.as_ref().map(|e| e.len() as i32) != Some(exprsize) {
                  return Ok(false);
                }
              }
            }
            MatchProperty::StatementRet
              if !self.check_and_set(ctx, &value.str_value(), MatchValue::Stat(stat))? => {
                return Ok(false);
              }
            _ => {}
          }
        }
        // IfStatement: iftype
        if let Some(d) = ctx.s(stat)?.as_if() {
          if let Some(r) = n.raw_rule(MatchProperty::StatementIftype) {
            if let RuleData::Int(t) = r.value {
              if d.iftype != t {
                return Ok(false);
              }
            }
          }
        }
        Ok(true)
      }
      Matchable::Expr(expr) => {
        if n.type_ != MATCHNODE_EXPRENT {
          return Ok(false);
        }
        let etype = ctx.e(expr)?.type_();
        for (key, value) in n.all_rules() {
          if key == MatchProperty::ExprentType {
            if let RuleData::ExprType(t) = &value.value {
              if Some(etype) != *t {
                return Ok(false);
              }
            }
          }
          if key == MatchProperty::ExprentRet && !self.check_and_set(ctx, &value.str_value(), MatchValue::Expr(expr))? {
            return Ok(false);
          }
        }

        let kind = ctx.e(expr)?.kind.clone();
        match kind {
          ExprKind::Const(c) => {
            for (key, value) in n.all_rules() {
              if key == MatchProperty::ExprentConsttype {
                if let RuleData::ConstType(t) = &value.value {
                  if t.as_ref() != Some(&c.const_type) {
                    return Ok(false);
                  }
                }
              } else if key == MatchProperty::ExprentConstvalue
                && value.is_variable()
                && !self.check_and_set(ctx, &value.str_value(), MatchValue::Const(c.value.clone()))?
              {
                return Ok(false);
              }
            }
            Ok(true)
          }
          ExprKind::Exit(e) => match n.raw_rule(MatchProperty::ExprentExittype) {
            Some(RuleValue { value: RuleData::ExitType(t), .. }) => Ok(t.map(|t| t == e.exit_type).unwrap_or(true)),
            _ => Ok(true),
          },
          ExprKind::Field(f) => match n.raw_rule(MatchProperty::ExprentName).cloned() {
            Some(rule) => {
              if rule.is_variable() {
                self.check_and_set(ctx, &rule.str_value(), MatchValue::Str(f.name.to_string()))
              } else {
                Ok(rule.str_value() == f.name)
              }
            }
            None => Ok(true),
          },
          ExprKind::Function(f) => match n.raw_rule(MatchProperty::ExprentFunctype) {
            Some(RuleValue { value: RuleData::FuncType(t), .. }) => Ok(t.map(|t| t == f.func_type).unwrap_or(true)),
            _ => Ok(true),
          },
          ExprKind::Invocation(inv) => {
            for (key, value) in n.all_rules() {
              let ok = match key {
                MatchProperty::ExprentParameter => {
                  !value.is_variable()
                    || match inv.lst_parameters.get(value.parameter.max(0) as usize) {
                      Some(p) if value.parameter >= 0 => self.check_and_set(ctx, &value.str_value(), MatchValue::Expr(*p))?,
                      _ => false,
                    }
                }
                MatchProperty::ExprentInvocationClass => value.str_value() == inv.classname,
                MatchProperty::ExprentInvocationSignature => value.str_value() == format!("{}{}", inv.name, inv.string_descriptor),
                MatchProperty::ExprentName => value.str_value() == inv.name,
                _ => true,
              };
              if !ok {
                return Ok(false);
              }
            }
            Ok(true)
          }
          ExprKind::Var(v) => match n.raw_rule(MatchProperty::ExprentVarIndex).cloned() {
            Some(rule) => {
              if rule.is_variable() {
                self.check_and_set(ctx, &rule.str_value(), MatchValue::Int(v.index))
              } else {
                let value = rule.str_value();
                let idx = value.parse::<i32>().map_err(|error| DecompError::number_format(format!("match rule variable index {value:?}: {error}")))?;
                Ok(v.index == idx)
              }
            }
            None => Ok(true),
          },
          _ => Ok(true),
        }
      }
    }
  }
}
