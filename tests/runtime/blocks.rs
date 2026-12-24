use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

#[test]
fn concurrent_block_requests_share_a_single_decode_and_cache_slot() -> Result<()> {
  let pack = RuntimePack::parse(BUILT_IN)?;
  let requests = AtomicUsize::new(0);
  std::thread::scope(|scope| -> Result<()> {
    let mut readers = Vec::new();
    for _ in 0..8 {
      readers.push(std::thread::Builder::new().spawn_scoped(scope, || -> Result<usize> {
        let slot = pack.block_slot(0);
        let data = slot.get_or_init(|| {
          requests.fetch_add(1, Ordering::Relaxed);
          pack.decode_block(0)
        });
        data.as_ref().map(Vec::len).map_err(Clone::clone)
      })?);
    }
    for reader in readers {
      let length = reader.join().map_err(|_| DecompError::illegal_state("runtime block reader failed"))??;
      assert!(length > 0);
    }
    Ok(())
  })?;
  assert_eq!(requests.load(Ordering::Relaxed), 1);
  assert_eq!(pack.cache.lock()?.len(), 1);
  let first = pack.block_slot(0);
  for b in 1..CACHED_BLOCKS as u32 {
    pack.block_slot(b);
  }
  assert!(Arc::ptr_eq(&first, &pack.block_slot(0)));
  pack.block_slot(CACHED_BLOCKS as u32);
  assert_eq!(pack.cache.lock()?.len(), CACHED_BLOCKS);
  assert!(Arc::ptr_eq(&first, &pack.block_slot(0)));
  Ok(())
}
