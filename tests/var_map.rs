//! Differential test of the SSA variable map against a straightforward ordered-map model.

use std::collections::BTreeMap;

use rustflower::modules::decompiler::exps::STACK_BASE;
use rustflower::modules::decompiler::sforms::var_map::{VarMap, VersionSet};

type Model = BTreeMap<i32, Vec<i32>>;

/// Deterministic pseudo random numbers (xorshift).
struct Rng(u64);

impl Rng {
  fn next(&mut self) -> u64 {
    self.0 ^= self.0 << 13;
    self.0 ^= self.0 >> 7;
    self.0 ^= self.0 << 17;
    self.0
  }

  fn below(&mut self, n: u64) -> u64 {
    self.next() % n
  }
}

fn key(rng: &mut Rng) -> i32 {
  match rng.below(3) {
    0 => -1 - rng.below(4) as i32,
    1 => STACK_BASE + rng.below(4) as i32,
    _ => rng.below(6) as i32,
  }
}

fn set(versions: &[i32]) -> VersionSet {
  versions.iter().copied().collect()
}

fn model_entry_list(m: &Model) -> Vec<(i32, Vec<i32>)> {
  let mut res: Vec<(i32, Vec<i32>)> = Vec::new();
  res.extend(m.range(..0).rev().map(|(k, v)| (*k, v.clone())));
  res.extend(m.range(STACK_BASE..).map(|(k, v)| (*k, v.clone())));
  res.extend(m.range(0..STACK_BASE).map(|(k, v)| (*k, v.clone())));
  res
}

fn insert_sorted(v: &mut Vec<i32>, x: i32) {
  if let Err(p) = v.binary_search(&x) {
    v.insert(p, x);
  }
}

fn check(map: &VarMap, model: &Model) {
  let got: Vec<(i32, Vec<i32>)> = map.entry_list().map(|(k, v)| (k, v.iter().copied().collect())).collect();
  assert_eq!(got, model_entry_list(model));
  assert_eq!(map.len(), model.len());
  assert_eq!(map.is_empty(), model.is_empty());
  for k in -6..6 {
    assert_eq!(map.contains_key(k), model.contains_key(&k));
  }
}

#[test]
fn var_map_matches_model() {
  let mut rng = Rng(0x2545_f491_4f6c_dd1d);
  let mut maps: Vec<(VarMap, Model)> = vec![(VarMap::new(), Model::new()); 4];
  for _ in 0..200_000 {
    let a = rng.below(4) as usize;
    let b = rng.below(4) as usize;
    let op = rng.below(11);
    let k = key(&mut rng);
    let v = rng.below(5) as i32 + 1;
    match op {
      0 => {
        let versions: Vec<i32> = (0..rng.below(3) + 1).map(|_| rng.below(5) as i32 + 1).collect();
        let mut sorted = versions.clone();
        sorted.sort_unstable();
        sorted.dedup();
        maps[a].0.put(k, set(&versions));
        maps[a].1.insert(k, sorted);
      }
      1 => {
        maps[a].0.remove(k);
        maps[a].1.remove(&k);
      }
      2 => {
        maps[a].0.set_current_var(k, v);
        maps[a].1.insert(k, vec![v]);
      }
      3 => {
        maps[a].0.remove_all_fields();
        maps[a].1.retain(|k, _| *k >= 0);
      }
      4 => {
        maps[a].0.remove_all_stacks();
        maps[a].1.retain(|k, _| *k < STACK_BASE);
      }
      5..=7 => {
        let (other, other_model) = maps[b].clone();
        let (map, model) = &mut maps[a];
        match op {
          5 => {
            map.union(&other);
            for (k, second) in &other_model {
              let first = model.entry(*k).or_default();
              for x in second {
                insert_sorted(first, *x);
              }
            }
          }
          6 => {
            map.intersection(&other);
            model.retain(|k, own| match other_model.get(k) {
              Some(second) => {
                own.retain(|x| second.contains(x));
                !own.is_empty()
              }
              None => false,
            });
          }
          _ => {
            map.complement(&other);
            if !other_model.is_empty() {
              model.retain(|k, own| {
                if let Some(second) = other_model.get(k) {
                  own.retain(|x| !second.contains(x));
                  !own.is_empty()
                } else {
                  true
                }
              });
            }
          }
        }
      }
      8 => {
        if let Some(s) = maps[a].0.get_mut(k) {
          s.insert(v);
        }
        if let Some(s) = maps[a].1.get_mut(&k) {
          insert_sorted(s, v);
        }
      }
      9 => {
        // copies share their entries until one of them changes
        maps[b] = maps[a].clone();
      }
      _ => {
        assert_eq!(maps[a].0 == maps[b].0, maps[a].1 == maps[b].1);
      }
    }
    check(&maps[a].0, &maps[a].1);
    check(&maps[b].0, &maps[b].1);
  }
}
