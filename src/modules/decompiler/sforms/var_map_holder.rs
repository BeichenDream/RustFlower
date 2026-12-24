//! Port of `VarMapHolder`: holds the variable maps of an expression and handles the
//! definite assignment rules of section 16 of the Java language specification.
//!
//! It is either in the *normal* state (`if_false` is `None`) or in the *split* state, where
//! `if_true` holds the variable data when the expression is true and `if_false` the data
//! when it is false. Both maps are owned, so they can always be mutated independently.

use crate::error::{DecompError, Result};
use crate::modules::decompiler::sforms::var_map::VarMap;

#[derive(Debug, Clone)]
pub struct VarMapHolder {
  if_true: VarMap,
  if_false: Option<VarMap>,
}

impl VarMapHolder {
  /// `ofNormal(holder)` (copies the map)
  pub fn of_normal(map: &VarMap) -> Self {
    VarMapHolder { if_true: map.clone(), if_false: None }
  }

  /// `ofNormal(map)` with a map that is not used otherwise (no copy).
  pub fn of_normal_owned(map: VarMap) -> Self {
    VarMapHolder { if_true: map, if_false: None }
  }

  /// The variable map for the related expression, in case it is true.
  pub fn get_if_true(&self) -> &VarMap {
    &self.if_true
  }

  pub fn get_if_true_mut(&mut self) -> &mut VarMap {
    &mut self.if_true
  }

  /// The variable map for the related expression, in case it is false.
  pub fn get_if_false(&self) -> &VarMap {
    self.if_false.as_ref().unwrap_or(&self.if_true)
  }

  /// Transfers the maps to the node's output slots.
  pub(super) fn into_parts(self) -> (VarMap, Option<VarMap>) {
    (self.if_true, self.if_false)
  }

  /// Merges the holder from a split state to a normal state.
  pub fn to_normal(&mut self) -> &mut VarMap {
    if let Some(f) = self.if_false.take() {
      if !f.is_empty() {
        self.if_true.union(&f);
      }
    }
    &mut self.if_true
  }

  /// The variable map of a holder in the normal state.
  pub fn get_normal(&mut self) -> Result<&mut VarMap> {
    self.assert_is_normal()?;
    Ok(&mut self.if_true)
  }

  pub fn assert_is_normal(&self) -> Result<()> {
    if self.is_normal() {
      Ok(())
    } else {
      Err(DecompError::illegal_state("Assertion failed: VarMapHolder is not in normal state"))
    }
  }

  /// Sets the "normal" variable map to the given map.
  pub fn set_normal(&mut self, normal: VarMap) {
    self.if_false = None;
    self.if_true = normal;
  }

  /// Takes over the maps of another holder.
  pub fn set(&mut self, other: VarMapHolder) {
    self.if_true = other.if_true;
    self.if_false = other.if_false;
  }

  /// Merges the given variable map with the "ifTrue" map.
  pub fn merge_if_true(&mut self, map2: &VarMap) {
    if map2.is_empty() {
      return;
    }
    self.make_fully_mutable();
    self.if_true.union(map2);
  }

  /// Merges the given variable map with the "ifFalse" map.
  pub fn merge_if_false(&mut self, map2: &VarMap) {
    if map2.is_empty() {
      return;
    }
    self.make_fully_mutable();
    if let Some(f) = &mut self.if_false {
      f.union(map2);
    }
  }

  /// Merges the given variable map with the "normal" map.
  pub fn merge_normal(&mut self, map2: &VarMap) -> Result<()> {
    self.assert_is_normal()?;
    if !map2.is_empty() {
      self.if_true.union(map2);
    }
    Ok(())
  }

  pub fn is_normal(&self) -> bool {
    self.if_false.is_none()
  }

  /// Swaps the "ifTrue" and "ifFalse" maps.
  pub fn swap(&mut self) {
    if let Some(f) = &mut self.if_false {
      std::mem::swap(&mut self.if_true, f);
    }
  }

  /// Makes sure that `if_true` and `if_false` are two different maps.
  pub fn make_fully_mutable(&mut self) {
    if self.if_false.is_none() {
      self.if_false = Some(self.if_true.clone());
    }
  }

  pub fn remove_all_fields(&mut self) {
    if let Some(f) = &mut self.if_false {
      f.remove_all_fields();
    }
    self.if_true.remove_all_fields();
  }

  /// Takes the "ifFalse" map out of the holder (the holder stays with `if_true` only).
  pub fn take_if_false(&mut self) -> Option<VarMap> {
    self.if_false.take()
  }
}

