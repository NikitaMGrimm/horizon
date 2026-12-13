//! Retain numeric snapshots without retaining another copy of equal imported data.
use super::{BlockRegistry, data::Data};
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex, Weak},
};

struct Snapshot {
    data: Weak<Data>,
    installations: HashMap<usize, Weak<BlockRegistry>>,
}

// Separate mod lists never share a payload, even when their numeric rows happen to match.
// The cache holds weak references only: a snapshot or wrapper whose owners have all
// dropped it is pruned on the next intern, so successive games retain nothing.
static SNAPSHOTS: LazyLock<Mutex<HashMap<usize, Vec<Snapshot>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

impl BlockRegistry {
    /// Retain a registry for an immutable host installation.
    ///
    /// This is host plumbing, not a mod API. `mods` identifies the retained mod list;
    /// `parts` identifies its immutable Parts installation. Without a Parts identity,
    /// a future metadata owner is unknown, so only imported data may be shared.
    /// Worker resources and saved-state caches remain attached to each registry wrapper.
    /// The caller owns the shared wrapper; the cache keeps weak references only, so
    /// dropping the last owner releases the wrapper (and its snapshot data, when no
    /// other wrapper shares it) instead of leaking it for the process lifetime.
    #[doc(hidden)]
    pub fn intern(self, (mods, parts): (usize, Option<usize>)) -> Arc<Self> {
        let mut snapshots = SNAPSHOTS.lock().unwrap_or_else(|error| error.into_inner());
        if snapshots.len() > 1024 {
            snapshots.retain(|_, snapshots| {
                snapshots.retain(|snapshot| snapshot.data.upgrade().is_some());
                !snapshots.is_empty()
            });
        }
        let snapshots = snapshots.entry(mods).or_default();
        snapshots.retain(|snapshot| snapshot.data.upgrade().is_some());
        // Hold the upgraded snapshot data for the rest of the call: another
        // thread dropping the last external owner must not free it between
        // the search and the wrapper wrapping it below.
        let mut held: Option<(usize, Arc<Data>)> = None;
        for (index, snapshot) in snapshots.iter().enumerate() {
            if let Some(data) = snapshot.data.upgrade()
                && *data == *self.data
            {
                held = Some((index, data));
                break;
            }
        }
        let (index, data) = match held {
            Some(found) => found,
            None => {
                snapshots.push(Snapshot {
                    data: Arc::downgrade(&self.data),
                    installations: HashMap::new(),
                });
                (snapshots.len() - 1, Arc::clone(&self.data))
            }
        };
        let snapshot = &mut snapshots[index];
        snapshot
            .installations
            .retain(|_, wrapper| wrapper.upgrade().is_some());
        if let Some(parts) = parts
            && let Some(wrapper) = snapshot.installations.get(&parts).and_then(Weak::upgrade)
        {
            return wrapper;
        }
        let mut registry = self;
        registry.data = data;
        let registry = Arc::new(registry);
        if let Some(parts) = parts {
            snapshot
                .installations
                .insert(parts, Arc::downgrade(&registry));
        }
        registry
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::BlockStateId;

    fn registry(default: u32, reversed: bool) -> BlockRegistry {
        let states = if reversed {
            r#"[["",false,false,"",{"id":"test:lamp","properties":{"lit":"true"}}],["",false,false,"",{"id":"test:lamp","properties":{"lit":"false"}}]]"#
        } else {
            r#"[["",false,false,"",{"id":"test:lamp","properties":{"lit":"false"}}],["",false,false,"",{"id":"test:lamp","properties":{"lit":"true"}}]]"#
        };
        BlockRegistry::from_facts_json(
            format!(r#"{{"defaults":{{"test:lamp":{default}}},"states":{states}}}"#).as_bytes(),
        )
        .unwrap()
    }

    #[test]
    fn same_installation_reuses_wrapper_but_new_epoch_only_shares_data() {
        let first = registry(0, false).intern((101, Some(1)));
        assert!(first.mod_worker_resource.set(Arc::new(42_u32)).is_ok());
        let same = registry(0, false).intern((101, Some(1)));
        assert!(Arc::ptr_eq(&first, &same));
        assert_eq!(
            same.mod_worker_resource
                .get()
                .unwrap()
                .downcast_ref::<u32>(),
            Some(&42)
        );
        let next = registry(0, false).intern((101, Some(2)));
        assert!(!Arc::ptr_eq(&first, &next));
        assert!(Arc::ptr_eq(&first.data, &next.data));
        assert!(next.mod_worker_resource.get().is_none());
    }

    #[test]
    fn different_mods_order_and_defaults_keep_distinct_payloads() {
        let first = registry(0, false).intern((102, Some(1)));
        let other_mods = registry(0, false).intern((103, Some(1)));
        let reordered = registry(1, true).intern((102, Some(1)));
        let defaults = registry(1, false).intern((102, Some(1)));
        for other in [&other_mods, &reordered, &defaults] {
            assert!(!Arc::ptr_eq(&first, other));
            assert!(!Arc::ptr_eq(&first.data, &other.data));
        }
        assert_eq!(first.default_state("test:lamp"), Some(BlockStateId(0)));
        assert_eq!(defaults.default_state("test:lamp"), Some(BlockStateId(1)));
        assert_eq!(
            first
                .state(BlockStateId(0))
                .unwrap()
                .properties
                .get("lit")
                .unwrap(),
            "false"
        );
        assert_eq!(
            reordered
                .state(BlockStateId(0))
                .unwrap()
                .properties
                .get("lit")
                .unwrap(),
            "true"
        );
    }

    #[test]
    fn unknown_installations_never_share_worker_owners() {
        let first = registry(0, false).intern((104, None));
        let next = registry(0, false).intern((104, None));
        assert!(!Arc::ptr_eq(&first, &next));
        assert!(Arc::ptr_eq(&first.data, &next.data));
    }

    #[test]
    fn dropped_wrapper_is_released_and_the_next_epoch_mints_a_fresh_one() {
        let first = registry(0, false).intern((105, Some(1)));
        assert!(first.mod_worker_resource.set(Arc::new(42_u32)).is_ok());
        let weak_first = Arc::downgrade(&first);
        let weak_data = Arc::downgrade(&first.data);
        drop(first);
        assert!(
            weak_first.upgrade().is_none(),
            "dropping the last owner releases the wrapper"
        );
        assert!(
            weak_data.upgrade().is_none(),
            "dropping the last owner releases the shared data too"
        );
        let next = registry(0, false).intern((105, Some(2)));
        assert!(next.mod_worker_resource.get().is_none());
        // The dropped epoch's wrapper is not resurrected from the cache.
        let revisit = registry(0, false).intern((105, Some(1)));
        assert!(revisit.mod_worker_resource.get().is_none());
        assert!(!Arc::ptr_eq(&next, &revisit));
        let same_epoch = registry(0, false).intern((105, Some(2)));
        assert!(Arc::ptr_eq(&next, &same_epoch));
    }
}
