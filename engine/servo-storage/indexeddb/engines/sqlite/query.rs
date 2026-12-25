/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: finds records in object stores and in indexes, in the order of their keys.

use rusqlite::types::Value;
use rusqlite::{Connection, Error, params_from_iter};
use storage_traits::indexeddb::{CursorDirection, CursorStep, IndexedDBKeyRange, IndexedDBKeyType};

use super::encoding;

/// Where to look, with the id that the object store or the index has in the database.
#[derive(Clone, Copy)]
pub(super) enum Source {
    Store(i32),
    Index(i32),
}

impl Source {
    fn id(&self) -> i32 {
        match self {
            Self::Store(id) | Self::Index(id) => *id,
        }
    }

    fn key_column(&self) -> &'static str {
        match self {
            Self::Store(_) => "r.key",
            Self::Index(_) => "r.value",
        }
    }

    fn primary_key_column(&self) -> &'static str {
        match self {
            Self::Store(_) => "r.key",
            Self::Index(_) => "r.object_data_key",
        }
    }

    fn data_column(&self, with_data: bool) -> &'static str {
        match (self, with_data) {
            (_, false) => "x''",
            (Self::Store(_), true) => "r.data",
            (Self::Index(_), true) => "d.data",
        }
    }

    fn table(&self, with_data: bool) -> &'static str {
        match (self, with_data) {
            (Self::Store(_), _) => "object_data AS r WHERE r.object_store_id = ?",
            (Self::Index(_), false) => "index_data AS r WHERE r.index_id = ?",
            // With CROSS JOIN, SQLite goes through the index first and so in the right order.
            (Self::Index(_), true) => {
                "index_data AS r CROSS JOIN object_data AS d \
                ON d.object_store_id = r.object_store_id AND d.key = r.object_data_key \
                WHERE r.index_id = ?"
            },
        }
    }
}

pub(super) struct Found {
    pub key: Vec<u8>,
    pub primary_key: Vec<u8>,
    /// Empty if it was not asked for.
    pub data: Vec<u8>,
}

fn encode(key: &IndexedDBKeyType) -> Value {
    Value::Blob(encoding::serialize(key))
}

/// Conditions that start with `AND`, for keys that are in the range.
pub(super) fn key_condition(
    column: &str,
    range: &IndexedDBKeyRange,
    values: &mut Vec<Value>,
) -> String {
    if let Some(key) = range.as_singleton() {
        values.push(encode(key));
        return format!(" AND {column} = ?");
    }
    let mut condition = String::new();
    if let Some(lower) = &range.lower {
        let operator = if range.lower_open { ">" } else { ">=" };
        condition += &format!(" AND {column} {operator} ?");
        values.push(encode(lower));
    }
    if let Some(upper) = &range.upper {
        let operator = if range.upper_open { "<" } else { "<=" };
        condition += &format!(" AND {column} {operator} ?");
        values.push(encode(upper));
    }
    condition
}

/// Finds the first `count` records in the range, or all if it is 0. With a `step`, finds the
/// record that the cursor goes to.
pub(super) fn select(
    connection: &Connection,
    source: Source,
    range: &IndexedDBKeyRange,
    step: Option<&CursorStep>,
    count: u32,
    with_data: bool,
) -> Result<Vec<Found>, Error> {
    let key = source.key_column();
    let primary_key = source.primary_key_column();
    let data = source.data_column(with_data);
    let table = source.table(with_data);
    let is_index = matches!(source, Source::Index(_));

    let mut values = vec![source.id().into()];
    let mut conditions = key_condition(key, range, &mut values);
    let mut backwards = false;
    let mut each_key_once = false;
    let mut skipped = 0;
    if let Some(step) = step {
        backwards = matches!(
            step.direction,
            CursorDirection::Prev | CursorDirection::PrevUnique
        );
        each_key_once = is_index &&
            matches!(
                step.direction,
                CursorDirection::NextUnique | CursorDirection::PrevUnique
            );
        skipped = step.count.saturating_sub(1);
        let beyond = if backwards { "<" } else { ">" };

        if let Some(to) = &step.key {
            if let Some(to_primary) = step.primary_key.as_ref().filter(|_| is_index) {
                conditions += &format!(" AND ({key}, {primary_key}) {beyond}= (?, ?)");
                values.push(encode(to));
                values.push(encode(to_primary));
            } else {
                conditions += &format!(" AND {key} {beyond}= ?");
                values.push(encode(to));
            }
        }
        if let Some(position) = &step.position {
            match &step.object_store_position {
                Some(primary_position) if is_index && !each_key_once => {
                    conditions += &format!(" AND ({key}, {primary_key}) {beyond} (?, ?)");
                    values.push(encode(position));
                    values.push(encode(primary_position));
                },
                _ => {
                    conditions += &format!(" AND {key} {beyond} ?");
                    values.push(encode(position));
                },
            }
        }
    }

    let order = if backwards { "DESC" } else { "ASC" };
    let mut sql = if each_key_once {
        // The other columns are those of the row with the lowest primary key, as SQLite promises
        // for MIN().
        format!(
            "SELECT {key}, MIN({primary_key}), {data} FROM {table}{conditions} \
            GROUP BY {key} ORDER BY {key} {order}"
        )
    } else if is_index {
        format!(
            "SELECT {key}, {primary_key}, {data} FROM {table}{conditions} \
            ORDER BY {key} {order}, {primary_key} {order}"
        )
    } else {
        format!(
            "SELECT {key}, {primary_key}, {data} FROM {table}{conditions} ORDER BY {key} {order}"
        )
    };
    if count > 0 || skipped > 0 {
        sql += " LIMIT ? OFFSET ?";
        values.push(if count > 0 { count.into() } else { (-1).into() });
        values.push(skipped.into());
    }

    connection
        .prepare_cached(&sql)?
        .query_map(params_from_iter(values), |row| {
            Ok(Found {
                key: row.get(0)?,
                primary_key: row.get(1)?,
                data: row.get(2)?,
            })
        })?
        .collect()
}

pub(super) fn count(
    connection: &Connection,
    source: Source,
    range: &IndexedDBKeyRange,
) -> Result<u64, Error> {
    let mut values = vec![source.id().into()];
    let conditions = key_condition(source.key_column(), range, &mut values);
    let count: i64 = connection
        .prepare_cached(&format!(
            "SELECT COUNT(*) FROM {}{conditions}",
            source.table(false)
        ))?
        .query_row(params_from_iter(values), |row| row.get(0))?;
    Ok(count as u64)
}
