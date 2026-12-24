//! Shares the equal strings of the constant pools of the classes of a decompilation: most strings
//! of a class repeat in many other classes (attribute names, descriptors, names of classes and
//! members), all pools refer to one copy of each.
//!
//! The most common strings are static (their copies are never reference counted, so threads that
//! load classes at the same time do not compete for them).

use std::hash::BuildHasher;
use std::sync::Mutex;

use arcstr::ArcStr;
use hashbrown::HashTable;

/// Independently locked parts of the set (the classes of the runtime are loaded by all threads).
const SHARDS: usize = 16;

/// Strings of nearly every class.
const COMMON: &[ArcStr] = &[
  arcstr::literal!("Code"),
  arcstr::literal!("LineNumberTable"),
  arcstr::literal!("LocalVariableTable"),
  arcstr::literal!("LocalVariableTypeTable"),
  arcstr::literal!("StackMapTable"),
  arcstr::literal!("SourceFile"),
  arcstr::literal!("Signature"),
  arcstr::literal!("InnerClasses"),
  arcstr::literal!("Exceptions"),
  arcstr::literal!("ConstantValue"),
  arcstr::literal!("Deprecated"),
  arcstr::literal!("Synthetic"),
  arcstr::literal!("EnclosingMethod"),
  arcstr::literal!("BootstrapMethods"),
  arcstr::literal!("MethodParameters"),
  arcstr::literal!("NestHost"),
  arcstr::literal!("NestMembers"),
  arcstr::literal!("RuntimeVisibleAnnotations"),
  arcstr::literal!("RuntimeInvisibleAnnotations"),
  arcstr::literal!("RuntimeVisibleParameterAnnotations"),
  arcstr::literal!("RuntimeVisibleTypeAnnotations"),
  arcstr::literal!("AnnotationDefault"),
  arcstr::literal!("this"),
  arcstr::literal!("<init>"),
  arcstr::literal!("<clinit>"),
  arcstr::literal!("()V"),
  arcstr::literal!("()Z"),
  arcstr::literal!("()I"),
  arcstr::literal!("()Ljava/lang/String;"),
  arcstr::literal!("()Ljava/lang/Object;"),
  arcstr::literal!("(Ljava/lang/Object;)Z"),
  arcstr::literal!("(Ljava/lang/String;)V"),
  arcstr::literal!("I"),
  arcstr::literal!("J"),
  arcstr::literal!("Z"),
  arcstr::literal!("V"),
  arcstr::literal!("java/lang/Object"),
  arcstr::literal!("Ljava/lang/Object;"),
  arcstr::literal!("java/lang/String"),
  arcstr::literal!("Ljava/lang/String;"),
  arcstr::literal!("java/lang/Class"),
  arcstr::literal!("Ljava/lang/Class;"),
  arcstr::literal!("java/lang/Throwable"),
  arcstr::literal!("java/lang/StringBuilder"),
  arcstr::literal!("append"),
  arcstr::literal!("(Ljava/lang/String;)Ljava/lang/StringBuilder;"),
  arcstr::literal!("toString"),
  arcstr::literal!("equals"),
  arcstr::literal!("hashCode"),
  arcstr::literal!("value"),
  arcstr::literal!("get"),
  arcstr::literal!("java/lang/invoke/LambdaMetafactory"),
  arcstr::literal!("metafactory"),
  arcstr::literal!("java/lang/invoke/MethodHandles$Lookup"),
  arcstr::literal!("Lookup"),
  arcstr::literal!("java/lang/invoke/MethodHandles"),
  arcstr::literal!(
    "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;Ljava/lang/invoke/MethodType;Ljava/lang/invoke/MethodHandle;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;"
  ),
  arcstr::literal!("java/util/Objects"),
  arcstr::literal!("requireNonNull"),
  arcstr::literal!("(Ljava/lang/Object;)Ljava/lang/Object;"),
];

pub struct StringInterner {
  shards: [Mutex<HashTable<ArcStr>>; SHARDS],
}

fn hash(s: &str) -> u64 {
  foldhash::fast::FixedState::default().hash_one(s)
}

fn shard_of(h: u64) -> usize {
  // not the bits hashbrown uses for the buckets and tags in a shard
  ((h >> 32) as usize) % SHARDS
}

impl Default for StringInterner {
  fn default() -> Self {
    let interner = StringInterner { shards: Default::default() };
    for s in COMMON {
      let h = hash(s);
      if let Some(Ok(mut table)) = interner.shards.get(shard_of(h)).map(|m| m.lock()) {
        if table.find(h, |x| x == s).is_none() {
          table.insert_unique(h, s.clone(), |x| hash(x));
        }
      }
    }
    interner
  }
}

impl StringInterner {
  /// Drops the strings no one but the interner has.
  pub fn drop_unused(&self) {
    for shard in &self.shards {
      if let Ok(mut table) = shard.lock() {
        table.retain(|s| ArcStr::strong_count(s).is_none_or(|n| n > 1));
        table.shrink_to_fit(|x| hash(x));
      }
    }
  }

  /// The shared copy of the string.
  pub fn intern(&self, s: &str) -> ArcStr {
    let h = hash(s);
    let mut table = match self.shards.get(shard_of(h)).map(|m| m.lock()) {
      Some(Ok(t)) => t,
      _ => return ArcStr::from(s),
    };
    if let Some(found) = table.find(h, |x| x.as_str() == s) {
      return found.clone();
    }
    let new = ArcStr::from(s);
    table.insert_unique(h, new.clone(), |x| hash(x));
    new
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn shares() {
    let interner = StringInterner::default();
    let a = interner.intern("org/example/A");
    let b = interner.intern("org/example/A");
    assert!(ArcStr::ptr_eq(&a, &b));
    let code = interner.intern("Code");
    assert!(ArcStr::is_static(&code));
    assert_eq!(interner.intern("x"), "x");
  }
}
