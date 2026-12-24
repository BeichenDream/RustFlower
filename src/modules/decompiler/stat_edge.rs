//! Port of `StatEdge`: a connection between two statements.

use crate::ir::StatId;

/// Represents direct control flow between 2 statements.
pub const TYPE_REGULAR: i32 = 1;
/// Implicit control flow between any statement in a try block and the catch blocks.
pub const TYPE_EXCEPTION: i32 = 2;
/// Control flow out of a statement and to the next statement (also returns).
pub const TYPE_BREAK: i32 = 4;
/// Control flow back up to a previous statement, marking a loop.
pub const TYPE_CONTINUE: i32 = 8;
/// Exits from finally blocks.
pub const TYPE_FINALLYEXIT: i32 = 32;

pub const TYPES: [i32; 5] = [TYPE_REGULAR, TYPE_EXCEPTION, TYPE_BREAK, TYPE_CONTINUE, TYPE_FINALLYEXIT];

#[derive(Debug, Clone)]
pub struct StatEdge {
  pub type_: i32,
  pub source: StatId,
  pub destination: StatId,
  pub exceptions: Option<Vec<String>>,
  /// The statement that this edge is enclosed in (the target of labeled breaks/continues).
  pub closure: Option<StatId>,
  /// Whether this edge is labeled or not.
  pub labeled: bool,
  /// Whether this edge is explicitly defined or implicit.
  pub explicit: bool,
  /// Whether this edge can be inlined to simplify the decompiled output or not.
  pub can_inline: bool,
  /// If this edge is a continue edge set as a break edge for readability.
  pub phantom_continue: bool,
}

impl StatEdge {
  pub fn new(type_: i32, source: StatId, destination: StatId) -> Self {
    StatEdge {
      type_,
      source,
      destination,
      exceptions: None,
      closure: None,
      labeled: true,
      explicit: true,
      can_inline: true,
      phantom_continue: false,
    }
  }

  pub fn with_closure(type_: i32, source: StatId, destination: StatId, closure: Option<StatId>) -> Self {
    let mut e = Self::new(type_, source, destination);
    e.closure = closure;
    e
  }

  /// `new StatEdge(source, destination, exceptions)`: an exception edge.
  pub fn exception(source: StatId, destination: StatId, exceptions: Option<&Vec<String>>) -> Self {
    let mut e = Self::new(TYPE_EXCEPTION, source, destination);
    e.exceptions = exceptions.cloned();
    e
  }
}
