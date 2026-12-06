//! Hash-chained audit log records (SPEC §9.6, HIPAA audit controls).
//! Each record's hash covers the previous hash, so deleting or editing a past
//! record breaks verification of everything after it.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditRecord {
    pub at: String,
    pub actor: String,
    pub action: String,
    pub object: String,
    pub prev_hash: String,
    pub hash: String,
}

pub struct AuditChain;

impl AuditChain {
    pub const GENESIS: &'static str =
        "0000000000000000000000000000000000000000000000000000000000000000";

    pub fn compute(prev_hash: &str, at: &str, actor: &str, action: &str, object: &str) -> String {
        let mut h = blake3::Hasher::new_derive_key("dictate audit v1");
        for part in [prev_hash, at, actor, action, object] {
            h.update(&(part.len() as u64).to_le_bytes());
            h.update(part.as_bytes());
        }
        h.finalize().to_hex().to_string()
    }

    pub fn next(prev_hash: &str, at: &str, actor: &str, action: &str, object: &str) -> AuditRecord {
        AuditRecord {
            at: at.into(),
            actor: actor.into(),
            action: action.into(),
            object: object.into(),
            prev_hash: prev_hash.into(),
            hash: Self::compute(prev_hash, at, actor, action, object),
        }
    }

    /// Returns the index of the first broken record, if any.
    pub fn verify(records: &[AuditRecord]) -> Option<usize> {
        let mut prev = Self::GENESIS.to_string();
        for (i, r) in records.iter().enumerate() {
            if r.prev_hash != prev
                || r.hash != Self::compute(&prev, &r.at, &r.actor, &r.action, &r.object)
            {
                return Some(i);
            }
            prev = r.hash.clone();
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chain_detects_tampering() {
        let a = AuditChain::next(AuditChain::GENESIS, "t1", "user", "export", "s1");
        let b = AuditChain::next(&a.hash, "t2", "user", "delete", "s2");
        let mut log = vec![a, b];
        assert_eq!(AuditChain::verify(&log), None);
        log[0].object = "s9".into();
        assert_eq!(AuditChain::verify(&log), Some(0));
    }
}
