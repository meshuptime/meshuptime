//! WebAuthn ceremony state between *start* and *finish*, held in memory on the node that
//! started the ceremony: single use, short-lived and bounded (design § Passkeys). Behind a
//! load balancer the two requests need affinity; an unknown id means "start again".

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The store is at capacity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("too many sign-in ceremonies in progress")]
pub struct CeremonyFull;

#[derive(Debug)]
pub struct CeremonyStore<T> {
    ttl: Duration,
    capacity: usize,
    entries: Mutex<HashMap<String, (T, Instant)>>,
}

impl<T> CeremonyStore<T> {
    pub fn new(ttl: Duration, capacity: usize) -> CeremonyStore<T> {
        CeremonyStore {
            ttl,
            capacity,
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// Stores `value` under a fresh 128-bit random id (22 base64url characters).
    pub fn insert(&self, value: T, now: Instant) -> Result<String, CeremonyFull> {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let ttl = self.ttl;
        entries.retain(|_, (_, at)| now.saturating_duration_since(*at) <= ttl);
        if entries.len() >= self.capacity {
            return Err(CeremonyFull);
        }
        loop {
            let mut raw = [0u8; 16];
            rand::fill(&mut raw);
            let id = URL_SAFE_NO_PAD.encode(raw);
            if !entries.contains_key(&id) {
                entries.insert(id.clone(), (value, now));
                return Ok(id);
            }
        }
    }

    /// Removes and returns the state; `None` if unknown, already used or expired.
    pub fn take(&self, id: &str, now: Instant) -> Option<T> {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (value, at) = entries.remove(id)?;
        (now.saturating_duration_since(at) <= self.ttl).then_some(value)
    }

    /// Entries currently held (expired ones are swept on the next insert).
    pub fn len(&self) -> usize {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::time::{Duration, Instant};

    #[test]
    fn ceremony_take_is_single_use_and_expires() {
        let store = CeremonyStore::new(Duration::from_secs(300), 10);
        let t0 = Instant::now();
        let id = store.insert("state", t0).unwrap();
        assert_eq!(store.take(&id, t0 + Duration::from_secs(1)), Some("state"));
        assert_eq!(store.take(&id, t0 + Duration::from_secs(1)), None);
        let id = store.insert("late", t0).unwrap();
        assert_eq!(
            store.take(
                &id,
                t0 + Duration::from_secs(300) + Duration::from_millis(1)
            ),
            None
        );
        assert_eq!(store.take("unknown", t0), None);
    }

    #[test]
    fn ceremony_capacity() {
        let store = CeremonyStore::new(Duration::from_secs(10), 2);
        let t0 = Instant::now();
        store.insert(1, t0).unwrap();
        store.insert(2, t0).unwrap();
        assert!(matches!(store.insert(3, t0), Err(CeremonyFull)));
        assert_eq!(store.len(), 2);
        assert!(store.insert(4, t0 + Duration::from_secs(11)).is_ok());
        assert_eq!(store.len(), 1);
    }

    #[test]
    fn ceremony_ids_are_unique() {
        let store = CeremonyStore::new(Duration::from_secs(10), 2000);
        let t0 = Instant::now();
        let ids: HashSet<String> = (0..1000).map(|i| store.insert(i, t0).unwrap()).collect();
        assert_eq!(ids.len(), 1000);
        assert!(ids.iter().all(|id| id.len() == 22));
    }
}
