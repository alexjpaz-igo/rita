//! The rita store: one trait, three backends.
//!
//! - [`sqlite::SqliteStore`] is complete and is what local and single-machine modes use.
//! - [`postgres`] and [`remote`] are stubs behind the same trait. They must pass
//!   [`suite::run`] before they are wired in.
//!
//! Tables are created by the numbered files in `migrations/`; add a table by adding a file.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Implements [`Store`] for a stub backend: every method reports that the backend is not built.
#[macro_export]
#[doc(hidden)]
macro_rules! stub_store {
    ($ty:ty, $name:literal) => {
        impl $crate::Store for $ty {
            fn backend(&self) -> &'static str {
                $name
            }
            fn audit_append(&self, _: &NewAudit) -> Result<AuditRecord> {
                Err(stub($name))
            }
            fn audit_query(&self, _: &AuditQuery) -> Result<Vec<AuditRecord>> {
                Err(stub($name))
            }
            fn grant_put(&self, _: &Grant) -> Result<()> {
                Err(stub($name))
            }
            fn grant_get(&self, _: &str) -> Result<Option<Grant>> {
                Err(stub($name))
            }
            fn grant_list(&self, _: Option<&str>) -> Result<Vec<Grant>> {
                Err(stub($name))
            }
            fn meter_add(&self, _: &MeterRow) -> Result<()> {
                Err(stub($name))
            }
            fn meter_spend_since(&self, _: i64) -> Result<f64> {
                Err(stub($name))
            }
            fn meter_rows(&self, _: i64, _: usize) -> Result<Vec<MeterRow>> {
                Err(stub($name))
            }
            fn meter_unpriced_since(&self, _: i64) -> Result<u64> {
                Err(stub($name))
            }
            fn meter_price(&self, _: i64, _: f64) -> Result<()> {
                Err(stub($name))
            }
            fn usage_add(&self, _: &str, _: &str, _: u64, _: bool, _: bool) -> Result<()> {
                Err(stub($name))
            }
            fn usage_list(&self) -> Result<Vec<PluginUsage>> {
                Err(stub($name))
            }
            fn kv_get(&self, _: &str, _: &str) -> Result<Option<String>> {
                Err(stub($name))
            }
            fn kv_put(&self, _: &str, _: &str, _: &str, _: i64) -> Result<()> {
                Err(stub($name))
            }
            fn kv_list(&self, _: &str, _: &str) -> Result<Vec<(String, String)>> {
                Err(stub($name))
            }
            fn kv_delete(&self, _: &str, _: &str) -> Result<()> {
                Err(stub($name))
            }
        }
    };
}

#[doc(hidden)]
pub fn stub(name: &str) -> StoreError {
    StoreError(format!("the {name} backend is a stub (docs/status.md)"))
}

pub mod postgres;
pub mod remote;
#[cfg(feature = "sqlite")]
pub mod sqlite;
pub mod suite;

include!(concat!(env!("OUT_DIR"), "/migrations.rs"));

/// The `prev` of the first audit record.
pub const GENESIS: &str = "0000000000000000000000000000000000000000000000000000000000000000";

#[derive(Debug, Clone, PartialEq)]
pub struct StoreError(pub String);

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "store: {}", self.0)
    }
}

impl std::error::Error for StoreError {}

pub type Result<T> = std::result::Result<T, StoreError>;

/// One audit record to append. Inputs are never stored, only their hash.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NewAudit {
    pub ts_ms: i64,
    pub session: String,
    pub event: String,
    pub tool: String,
    /// `allow`, `deny`, `ask`, `granted`, `shadow_deny`, `grant_approved`, `alert`, ...
    pub decision: String,
    pub rule: String,
    pub layer: String,
    pub plugin: String,
    pub grant: String,
    pub input_hash: String,
    pub reason: String,
    /// A small JSON object of extra facts (timings, route). Never raw input.
    pub detail: String,
}

/// A stored audit record: [`NewAudit`] plus its place in the hash chain.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AuditRecord {
    pub seq: u64,
    #[serde(flatten)]
    pub body: NewAudit,
    pub prev: String,
    pub hash: String,
}

/// How many hex characters of a record's chain hash name it in a warning (`audit d791bbb`).
pub const AUDIT_REF_LEN: usize = 7;

/// The short reference a warning prints for a record: the first [`AUDIT_REF_LEN`] hex characters of its hash.
pub fn audit_ref(hash: &str) -> &str {
    hash.get(..AUDIT_REF_LEN).unwrap_or(hash)
}

/// The chain hash of a record: sha256 over the previous hash and every field, in a fixed order.
pub fn chain_hash(prev: &str, a: &NewAudit) -> String {
    let mut h = Sha256::new();
    h.update(prev.as_bytes());
    for field in [
        &a.ts_ms.to_string(),
        &a.session,
        &a.event,
        &a.tool,
        &a.decision,
        &a.rule,
        &a.layer,
        &a.plugin,
        &a.grant,
        &a.input_hash,
        &a.reason,
        &a.detail,
    ] {
        h.update([0x1f]);
        h.update(field.as_bytes());
    }
    hex(&h.finalize())
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Check a run of audit records (oldest first) against the chain. Returns the first bad `seq`.
pub fn verify_chain(records: &[AuditRecord]) -> std::result::Result<(), u64> {
    let mut prev: Option<&str> = None;
    for r in records {
        if prev.is_some_and(|p| p != r.prev) || chain_hash(&r.prev, &r.body) != r.hash {
            return Err(r.seq);
        }
        prev = Some(&r.hash);
    }
    Ok(())
}

#[derive(Debug, Clone, Default)]
pub struct AuditQuery {
    /// Only records with `seq` greater than this.
    pub after_seq: u64,
    pub session: Option<String>,
    pub decision: Option<String>,
    /// 0 means no limit.
    pub limit: usize,
    /// Return the newest `limit` records instead of the oldest. Results are always oldest first.
    pub newest: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Grant {
    pub id: String,
    pub name: String,
    /// `Some` scopes the grant to one session; `None` covers every session until it expires.
    pub session: Option<String>,
    /// `pending`, `active`, `denied` or `revoked`. An active grant past `expires_ms` is expired.
    pub status: String,
    pub rule: String,
    pub reason: String,
    pub requested_ms: i64,
    pub decided_ms: Option<i64>,
    pub expires_ms: Option<i64>,
    pub decided_by: String,
    /// The signed receipt of the operator's approval.
    pub receipt: String,
    /// What the request asked for: `session`, `duration` or empty (read as `session`).
    #[serde(default)]
    pub requested_scope: String,
    /// The duration the request asked for, when it named one.
    #[serde(default)]
    pub requested_duration_ms: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MeterRow {
    /// Assigned by the store; ignored by `meter_add`.
    #[serde(default)]
    pub id: i64,
    pub ts_ms: i64,
    pub session: String,
    pub plugin: String,
    pub model: String,
    pub purpose: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// `None`: the model had no price row. Unknown is never recorded as zero.
    pub usd: Option<f64>,
    /// True when `usd` is a list-price equivalent (a plan login), not money actually billed.
    pub list_price: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PluginUsage {
    pub plugin: String,
    pub day: String,
    pub calls: u64,
    pub wall_us_total: u64,
    pub wall_us_max: u64,
    pub timeouts: u64,
    pub errors: u64,
}

/// Everything the core persists. Backends must be safe to share across threads and, for SQLite,
/// across processes (the daemon, the fallback client and the operator CLI open the same file).
pub trait Store: Send + Sync {
    fn backend(&self) -> &'static str;

    /// Append one record and return it with its sequence number and chain hash.
    fn audit_append(&self, rec: &NewAudit) -> Result<AuditRecord>;
    fn audit_query(&self, q: &AuditQuery) -> Result<Vec<AuditRecord>>;

    /// Insert or replace a grant by id.
    fn grant_put(&self, g: &Grant) -> Result<()>;
    fn grant_get(&self, id: &str) -> Result<Option<Grant>>;
    /// Replace the grant only if its stored status is still `from_status`; false when it is not
    /// (someone else decided first). Backends override this to make it one atomic step.
    fn grant_decide(&self, g: &Grant, from_status: &str) -> Result<bool> {
        if self.grant_get(&g.id)?.is_none_or(|now| now.status != from_status) {
            return Ok(false);
        }
        self.grant_put(g).map(|()| true)
    }
    /// Grants, oldest first; `status` filters when given.
    fn grant_list(&self, status: Option<&str>) -> Result<Vec<Grant>>;

    fn meter_add(&self, row: &MeterRow) -> Result<()>;
    /// Money billed at or after `since_ms`: list-price rows and unpriced rows are not in the sum.
    fn meter_spend_since(&self, since_ms: i64) -> Result<f64>;
    fn meter_rows(&self, since_ms: i64, limit: usize) -> Result<Vec<MeterRow>>;
    /// How many billed rows at or after `since_ms` have no price. While this is not zero the
    /// spend total is a floor, not a total.
    fn meter_unpriced_since(&self, since_ms: i64) -> Result<u64>;
    /// Price one row that had none. A row that already has a price is left alone.
    fn meter_price(&self, id: i64, usd: f64) -> Result<()>;

    /// Add one plugin call to the per-day totals.
    fn usage_add(&self, plugin: &str, day: &str, wall_us: u64, timeout: bool, error: bool) -> Result<()>;
    fn usage_list(&self) -> Result<Vec<PluginUsage>>;

    fn kv_get(&self, ns: &str, key: &str) -> Result<Option<String>>;
    fn kv_put(&self, ns: &str, key: &str, value: &str, now_ms: i64) -> Result<()>;
    /// `(key, value)` pairs in a namespace whose key starts with `prefix`, in key order.
    fn kv_list(&self, ns: &str, prefix: &str) -> Result<Vec<(String, String)>>;
    fn kv_delete(&self, ns: &str, key: &str) -> Result<()>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chain_detects_tampering() {
        let a = NewAudit { event: "pre_tool".into(), decision: "deny".into(), ..NewAudit::default() };
        let h1 = chain_hash(GENESIS, &a);
        let r1 = AuditRecord { seq: 1, body: a.clone(), prev: GENESIS.into(), hash: h1.clone() };
        let mut r2 = AuditRecord { seq: 2, body: a.clone(), prev: h1.clone(), hash: chain_hash(&h1, &a) };
        assert_eq!(verify_chain(&[r1.clone(), r2.clone()]), Ok(()));
        r2.body.decision = "allow".into();
        assert_eq!(verify_chain(&[r1, r2]), Err(2));
    }
}
