use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const MAX_CHANGES: usize = 1024;
pub const MAX_CHANGES_BYTES: usize = 256 * 1024;

/// Only validated, quoted identifiers from a trusted local manifest reach SQL.
pub fn valid_name(s: &str) -> bool {
    (1..=63).contains(&s.len())
        && s.as_bytes()[0].is_ascii_lowercase()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        && !s.starts_with("sqlite_")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Schema {
    pub tables: BTreeMap<String, Table>,
}

/// Each shared table also has an immutable, non-null TEXT primary key named id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Table {
    pub columns: BTreeMap<String, Column>,
    pub append_only: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Column {
    Text,
    NullableText,
}

impl Schema {
    pub fn notes() -> Self {
        let table = Table {
            columns: ["title", "body", "color"]
                .into_iter()
                .map(|name| (name.into(), Column::Text))
                .collect(),
            append_only: false,
        };
        Self {
            tables: BTreeMap::from([("notes".into(), table)]),
        }
    }

    pub fn digest(&self) -> String {
        let bytes = serde_json::to_vec(self).expect("schema only contains string keys");
        hex::encode(Sha256::digest(bytes))
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            (1..=64).contains(&self.tables.len()),
            "expected 1–64 tables"
        );
        for (name, table) in &self.tables {
            ensure!(valid_name(name), "invalid table name {name}");
            ensure!(
                (1..=48).contains(&table.columns.len()),
                "expected 1–48 data columns"
            );
            for key in table.columns.keys() {
                ensure!(
                    valid_name(key) && !matches!(key.as_str(), "id" | "rowid" | "oid"),
                    "invalid data column {key}"
                );
            }
        }
        Ok(())
    }

    /// Validate both ends of the wire. A missing field is distinct from SQL NULL.
    pub fn check(&self, changes: &[Change]) -> Result<()> {
        ensure!(
            !changes.is_empty() && changes.len() <= MAX_CHANGES,
            "expected 1–1024 changes"
        );
        ensure!(
            serde_json::to_vec(changes)?.len() <= MAX_CHANGES_BYTES,
            "transaction too large"
        );
        let mut seen = BTreeSet::new();
        for c in changes {
            let table = self.tables.get(&c.table).context("unregistered table")?;
            ensure!(
                (1..=512).contains(&c.id.len()) && !c.id.contains('\0'),
                "invalid row id"
            );
            ensure!(seen.insert((&c.table, &c.id)), "duplicate row change");
            ensure!(
                !table.append_only || c.before.is_none(),
                "table is append-only"
            );
            match (&c.before, &c.after) {
                (None, None) => anyhow::bail!("empty change"),
                (Some(row), None) | (None, Some(row)) => {
                    ensure!(row.keys().eq(table.columns.keys()), "incomplete row")
                }
                (Some(old), Some(new)) => {
                    ensure!(
                        !old.is_empty() && old.keys().eq(new.keys()),
                        "different patch fields"
                    );
                    ensure!(old.iter().all(|(k, v)| v != &new[k]), "unchanged field");
                }
            }
            for row in c.before.iter().chain(c.after.iter()) {
                for (k, v) in row {
                    let ty = table.columns.get(k).context("unknown column")?;
                    ensure!(
                        v.is_some() || *ty == Column::NullableText,
                        "unexpected null"
                    );
                }
            }
        }
        Ok(())
    }
}

pub type Row = BTreeMap<String, Option<String>>;

/// Both images contain only changed columns in a patch. Inserts and deletes
/// carry a full image on the side where the row exists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    pub table: String,
    pub id: String,
    pub before: Option<Row>,
    pub after: Option<Row>,
}

impl Change {
    pub fn inverse(&self) -> Self {
        Self {
            table: self.table.clone(),
            id: self.id.clone(),
            before: self.after.clone(),
            after: self.before.clone(),
        }
    }

    pub fn overlaps(&self, other: &Self) -> bool {
        if self.table != other.table || self.id != other.id {
            return false;
        }
        match (&self.before, &self.after, &other.before, &other.after) {
            (Some(a), Some(_), Some(b), Some(_)) => a.keys().any(|k| b.contains_key(k)),
            _ => true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Open {
    pub anchor: String,
    pub epoch: String,
    pub schema: String,
    pub head: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Push {
    pub anchor: String,
    pub epoch: String,
    pub schema: String,
    pub replica: String,
    pub op: String,
    pub base: i64,
    pub changes: Vec<Change>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub op: String,
    pub seq: Option<i64>,
    pub conflict: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Commit {
    pub seq: i64,
    pub replica: String,
    pub op: String,
    pub changes: Vec<Change>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    /// Commit IDs immediately before and at the end of this page. The zero
    /// position has an empty ID. Both refer to the served history, independent
    /// of the operation IDs chosen by clients.
    pub previous: String,
    pub anchor: String,
    pub epoch: String,
    pub through: i64,
    pub commits: Vec<Commit>,
}

pub(crate) const SNAPSHOT_ROWS: usize = 2048;
pub(crate) const SNAPSHOT_BYTES: usize = 1024 * 1024;
// Independent patches can grow each of the 48 columns up to the change limit.
pub(crate) const MAX_SNAPSHOT_PAGE: usize = 49 * MAX_CHANGES_BYTES;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Snapshot {
    pub epoch: String,
    pub seq: i64,
    pub anchor: String,
    pub table: String,
    pub after: String,
    pub rows: Vec<(String, Row)>,
    pub done: bool,
}

impl Snapshot {
    pub fn digest(&self) -> Result<String> {
        Ok(hex::encode(Sha256::digest(serde_json::to_vec(self)?)))
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct SnapshotPage {
    pub data: Snapshot,
    pub checksum: String,
}
