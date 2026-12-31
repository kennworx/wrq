//! Maps fixed record shapes to typed SQL columns and ordered child rows.
//! Record values passed to and from Serde are transient; no SQL column contains a record payload.

use anyhow::{bail, Context, Result};
use rusqlite::{params_from_iter, types::Value as Sql};
use serde_json::{Map, Value};
use std::{fmt::Write, sync::LazyLock};

use crate::postgres_store::{insert_pg_rows, PgExecutor, PgParam};

/// The fixed set of fields the store accepts for a domain record.
#[derive(Clone, Copy)]
pub(crate) enum Shape {
    Text,
    Bool,
    I64,
    U64,
    Real,
    Object(&'static [(&'static str, Shape)]),
    Tuple(&'static [Shape]),
    List(&'static Shape),
    Map(&'static Shape),
    Either(&'static [Shape]),
}

/// A scalar SQL storage type. Unsigned values retain all 64 bits in a signed column.
#[derive(Clone, Copy)]
enum Scalar {
    Text,
    Bool,
    I64,
    U64,
    Real,
}

impl Scalar {
    const fn ddl(self) -> &'static str {
        match self {
            Self::Text => "TEXT",
            Self::Real => "DOUBLE PRECISION",
            Self::Bool | Self::I64 | Self::U64 => "BIGINT",
        }
    }

    fn write(self, value: Value) -> Result<Sql> {
        match (self, value) {
            (Self::Text, Value::String(value)) => Ok(Sql::Text(value)),
            (Self::Bool, Value::Bool(value)) => Ok(Sql::Integer(i64::from(value))),
            (Self::I64, Value::Number(value)) => Ok(Sql::Integer(
                value.as_i64().context("expected signed integer")?,
            )),
            (Self::U64, Value::Number(value)) => Ok(Sql::Integer(i64::from_ne_bytes(
                value
                    .as_u64()
                    .context("expected unsigned integer")?
                    .to_ne_bytes(),
            ))),
            (Self::Real, Value::Number(value)) => {
                Ok(Sql::Real(value.as_f64().context("expected real number")?))
            }
            (_, _) => bail!("value does not match {} column", self.ddl()),
        }
    }

    fn read(self, value: Sql) -> Result<Value> {
        match (self, value) {
            (_, Sql::Null) => Ok(Value::Null),
            (Self::Text, Sql::Text(value)) => Ok(value.into()),
            (Self::Bool, Sql::Integer(0)) => Ok(false.into()),
            (Self::Bool, Sql::Integer(1)) => Ok(true.into()),
            (Self::I64, Sql::Integer(value)) => Ok(value.into()),
            (Self::U64, Sql::Integer(value)) => Ok(u64::from_ne_bytes(value.to_ne_bytes()).into()),
            (Self::Real, Sql::Real(value)) => Ok(value.into()),
            (_, _) => bail!("invalid value in {} column", self.ddl()),
        }
    }

    fn decode_pg(self, value: Option<String>) -> Result<Sql> {
        let Some(value) = value else {
            return Ok(Sql::Null);
        };
        Ok(match self {
            Self::Text => Sql::Text(crate::postgres_store::decode_text(value)?),
            Self::Real => Sql::Real(value.parse()?),
            Self::Bool | Self::I64 | Self::U64 => Sql::Integer(value.parse()?),
        })
    }
}

/// A compiled value layout: nested structs share a row, collections have child tables.
enum Node {
    Scalar(usize, Scalar),
    Object(usize, Vec<(&'static str, Self)>),
    Tuple(usize, Vec<Self>),
    Collection(usize, usize, Box<Self>, Collection),
    Either(usize, Vec<(Shape, Self)>),
}

/// Determines how child rows are associated with their collection.
#[derive(Clone, Copy)]
enum Collection {
    List,
    Map,
}

/// One row consists solely of scalar SQL values.
type Row = Vec<Sql>;

struct Table {
    name: String,
    parent: Option<usize>,
    columns: Vec<(String, Scalar)>,
}

/// A compiled SQL layout shared by both ledger backends.
pub(crate) struct Record {
    root: Node,
    tables: Vec<Table>,
}

pub(crate) static JOBS: LazyLock<Record> =
    LazyLock::new(|| Record::new("ledger_job", crate::job_columns::JOB));
pub(crate) static STATE: LazyLock<Record> =
    LazyLock::new(|| Record::new("ledger_state", crate::state_columns::STATE));

// Schema 22 predates registration reuse. Use the compiled names here, since the same
// forge settings appear in the ledger, pool hosts and enrollment under different paths.
pub(super) fn registration_columns() -> impl Iterator<Item = (&'static str, &'static str)> {
    STATE.tables.iter().chain(&JOBS.tables).flat_map(|table| {
        table
            .columns
            .iter()
            .filter(|(name, _)| name.ends_with("__reuse_registration"))
            .map(move |(name, _)| (table.name.as_str(), name.as_str()))
    })
}

pub(crate) fn job_rows(job: &crate::Job) -> Result<Rows> {
    JOBS.encode(crate::db_records::to_value(job)?)
        .with_context(|| format!("encode job {}", job.id))
}

pub(crate) fn decode_job(fields: Value, id: &str, ended: bool) -> Result<crate::Job> {
    let job: crate::Job =
        crate::db_records::from_value(fields).with_context(|| format!("decode job {id}"))?;
    anyhow::ensure!(
        job.id == id && (job.phase == wrq_runner::Phase::Ended) == ended,
        "invalid saved job {id}"
    );
    Ok(job)
}

pub(crate) fn state_rows(state: &crate::State) -> Result<Rows> {
    STATE.encode(crate::db_records::to_value(state)?)
}

pub(crate) fn decode_state(fields: Value) -> Result<crate::State> {
    Ok(crate::db_records::from_value(fields)?)
}

/// The typed SQL rows for one independent record; child positions are local to a record.
#[derive(PartialEq)]
pub(crate) struct Rows(Vec<Vec<Row>>);

impl Rows {
    /// Total logical bytes of the columns, excluding database row/index overhead.
    pub(crate) fn bytes(&self) -> u64 {
        self.0
            .iter()
            .flatten()
            .flatten()
            .map(|value| match value {
                Sql::Null => 0,
                Sql::Integer(_) | Sql::Real(_) => 8,
                Sql::Text(text) => text.len() as u64,
                Sql::Blob(blob) => blob.len() as u64,
            })
            .sum()
    }
}

fn ident(prefix: &str, name: &str) -> String {
    let full = format!("{prefix}__{name}");
    if full.len() <= 63 {
        return full;
    }
    // PostgreSQL silently truncates names at 63 bytes. Keep a stable suffix for long paths.
    let suffix = wrq_core::sha256(full.as_bytes());
    format!("{}__{}", &full[..45], &suffix[..16])
}

impl Record {
    fn new(name: &str, shape: Shape) -> Self {
        let mut tables = vec![Table {
            name: name.into(),
            parent: None,
            columns: Vec::new(),
        }];
        let root = compile(&mut tables, 0, "value", shape);
        Self { root, tables }
    }

    pub(crate) fn ddl(&self) -> impl Iterator<Item = String> + '_ {
        self.tables.iter().map(|table| {
            let mut sql = format!("CREATE TABLE IF NOT EXISTS {} (record_id TEXT NOT NULL", table.name);
            for (index, (name, scalar)) in table.columns.iter().enumerate() {
                let required = if table.parent.is_some() && index < 3 { " NOT NULL" } else { "" };
                write!(sql, ", {name} {}{required}", scalar.ddl()).expect("String write is infallible");
            }
            if let Some(parent) = table.parent {
                let (foreign, referenced) = if parent == 0 { ("record_id", "record_id") }
                    else { ("record_id, parent_row", "record_id, row_no") };
                write!(sql, ", PRIMARY KEY (record_id, row_no), UNIQUE (record_id,parent_row,item_key), FOREIGN KEY ({foreign}) REFERENCES {} ({referenced}) ON DELETE CASCADE)", self.tables[parent].name).expect("String write is infallible");
            } else {
                sql.push_str(", PRIMARY KEY (record_id))");
            }
            sql
        })
    }

    pub(crate) fn encode(&self, value: Value) -> Result<Rows> {
        let mut tables = vec![Vec::new(); self.tables.len()];
        let mut row = vec![Sql::Null; self.tables[0].columns.len()];
        self.root.encode(self, &mut tables, &mut row, 0, value)?;
        tables[0].push(row);
        Ok(Rows(tables))
    }

    fn decode(&self, mut read: impl FnMut(&Table) -> Result<Vec<Row>>) -> Result<Option<Value>> {
        let mut rows = read(&self.tables[0])?;
        let Some(mut row) = rows.pop() else {
            return Ok(None);
        };
        let mut children = (0..self.tables.len()).map(|_| None).collect::<Vec<_>>();
        self.root
            .decode(self, &mut children, &mut read, &mut row, 0)
            .map(Some)
    }

    pub(crate) fn sqlite_read(
        &self,
        db: &rusqlite::Connection,
        key: &str,
    ) -> Result<Option<Value>> {
        self.sqlite_read_without(db, key, &[])
    }

    /// The read-only enrollment preflight can run before the first writable open.
    pub(super) fn sqlite_read_without(
        &self,
        db: &rusqlite::Connection,
        key: &str,
        missing: &[(&str, &str)],
    ) -> Result<Option<Value>> {
        self.decode(|table| {
            let sql = table.select("?1", missing);
            let mut query = db.prepare_cached(&sql)?;
            let rows = query.query_map([key], |row| {
                (0..table.columns.len())
                    .map(|index| row.get(index))
                    .collect()
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    pub(crate) fn sqlite_write(
        &self,
        db: &rusqlite::Connection,
        key: &str,
        rows: &Rows,
    ) -> Result<()> {
        self.sqlite_delete(db, key)?;
        for (table, data) in self
            .tables
            .iter()
            .zip(&rows.0)
            .filter(|(_, data)| !data.is_empty())
        {
            let sql = table.sqlite_insert();
            let mut insert = db.prepare_cached(&sql)?;
            for row in data {
                insert.execute(params_from_iter(
                    std::iter::once(&key as &dyn rusqlite::ToSql)
                        .chain(row.iter().map(|value| value as &dyn rusqlite::ToSql)),
                ))?;
            }
        }
        Ok(())
    }

    pub(crate) fn sqlite_delete(&self, db: &rusqlite::Connection, key: &str) -> Result<()> {
        db.execute(
            &format!("DELETE FROM {} WHERE record_id=?1", self.tables[0].name),
            [key],
        )?;
        Ok(())
    }

    pub(crate) fn pg_read(&self, db: &impl PgExecutor, key: &str) -> Result<Option<Value>> {
        self.decode(|table| {
            let rows = db.query(&table.select("$1", &[]), &[PgParam::text(key)])?;
            rows.into_iter()
                .map(|row| {
                    row.into_iter()
                        .zip(&table.columns)
                        .map(|(value, (_, scalar))| scalar.decode_pg(value))
                        .collect()
                })
                .collect()
        })
    }

    pub(crate) fn pg_write(&self, db: &impl PgExecutor, key: &str, rows: &Rows) -> Result<()> {
        self.pg_delete(db, key)?;
        for (table, data) in self
            .tables
            .iter()
            .zip(&rows.0)
            .filter(|(_, data)| !data.is_empty())
        {
            insert_pg_rows(
                db,
                &table.insert_prefix(),
                key,
                table.columns.len(),
                data,
                |_, row| {
                    row.iter().map(|value| match value {
                        Sql::Null => PgParam::Null,
                        Sql::Text(text) => PgParam::text(text),
                        Sql::Integer(value) => PgParam::Int(*value),
                        Sql::Real(value) => PgParam::Text(value.to_string()),
                        Sql::Blob(_) => unreachable!("record layout has no blob columns"),
                    })
                },
            )?;
        }
        Ok(())
    }

    pub(crate) fn pg_delete(&self, db: &impl PgExecutor, key: &str) -> Result<()> {
        db.execute(
            &format!("DELETE FROM {} WHERE record_id=$1", self.tables[0].name),
            &[PgParam::text(key)],
        )?;
        Ok(())
    }
}

impl Table {
    fn select(&self, key: &str, missing: &[(&str, &str)]) -> String {
        let mut sql = String::from("SELECT ");
        for (index, (name, _)) in self.columns.iter().enumerate() {
            if index != 0 {
                sql.push(',');
            }
            if missing.contains(&(self.name.as_str(), name.as_str())) {
                sql.push_str("NULL");
            } else {
                sql.push_str(name);
            }
        }
        write!(sql, " FROM {} WHERE record_id={key}", self.name)
            .expect("String write is infallible");
        if self.columns[0].0 == "row_no" {
            sql.push_str(" ORDER BY row_no");
        }
        sql
    }

    fn insert_prefix(&self) -> String {
        let mut sql = format!("INSERT INTO {} (record_id", self.name);
        for (name, _) in &self.columns {
            write!(sql, ",{name}").expect("String write is infallible");
        }
        sql.push_str(") VALUES ");
        sql
    }

    fn sqlite_insert(&self) -> String {
        let mut sql = self.insert_prefix();
        sql.push_str("(?1");
        for index in 2..=self.columns.len() + 1 {
            write!(sql, ",?{index}").expect("String write is infallible");
        }
        sql.push(')');
        sql
    }
}

fn column(tables: &mut [Table], table: usize, name: String, kind: Scalar) -> usize {
    let columns = &mut tables[table].columns;
    assert!(
        columns.iter().all(|(old, _)| old != &name),
        "duplicate storage column {name}"
    );
    let index = columns.len();
    columns.push((name, kind));
    index
}

fn compile(tables: &mut Vec<Table>, table: usize, name: &str, shape: Shape) -> Node {
    let scalar = match shape {
        Shape::Text => Scalar::Text,
        Shape::Bool => Scalar::Bool,
        Shape::I64 => Scalar::I64,
        Shape::U64 => Scalar::U64,
        Shape::Real => Scalar::Real,
        Shape::Object(fields) => {
            let present = column(tables, table, ident(name, "present"), Scalar::Bool);
            let fields = fields
                .iter()
                .map(|(field, shape)| (*field, compile(tables, table, &ident(name, field), *shape)))
                .collect();
            return Node::Object(present, fields);
        }
        Shape::Tuple(fields) => {
            let present = column(tables, table, ident(name, "present"), Scalar::Bool);
            let fields = fields
                .iter()
                .enumerate()
                .map(|(index, shape)| {
                    compile(tables, table, &ident(name, &index.to_string()), *shape)
                })
                .collect();
            return Node::Tuple(present, fields);
        }
        Shape::List(child) | Shape::Map(child) => {
            let present = column(tables, table, ident(name, "present"), Scalar::Bool);
            let child_table = tables.len();
            let child_name = ident(&tables[table].name, name);
            assert!(
                tables.iter().all(|old| old.name != child_name),
                "duplicate storage table {child_name}"
            );
            let (kind, key) = if matches!(shape, Shape::List(_)) {
                (Collection::List, Scalar::I64)
            } else {
                (Collection::Map, Scalar::Text)
            };
            tables.push(Table {
                name: child_name,
                parent: Some(table),
                columns: vec![
                    ("row_no".into(), Scalar::I64),
                    ("parent_row".into(), Scalar::I64),
                    ("item_key".into(), key),
                ],
            });
            let child = compile(tables, child_table, "value", *child);
            return Node::Collection(present, child_table, Box::new(child), kind);
        }
        Shape::Either(variants) => {
            let tag = column(tables, table, ident(name, "variant"), Scalar::I64);
            let variants = variants
                .iter()
                .enumerate()
                .map(|(index, shape)| {
                    (
                        *shape,
                        compile(tables, table, &ident(name, &index.to_string()), *shape),
                    )
                })
                .collect();
            return Node::Either(tag, variants);
        }
    };
    Node::Scalar(column(tables, table, name.into(), scalar), scalar)
}

fn matches_shape(shape: Shape, value: &Value) -> bool {
    match (shape, value) {
        (_, Value::Null)
        | (Shape::Text, Value::String(_))
        | (Shape::Bool, Value::Bool(_))
        | (Shape::Real, Value::Number(_)) => true,
        (Shape::I64, Value::Number(value)) => value.is_i64(),
        (Shape::U64, Value::Number(value)) => value.is_u64(),
        (Shape::Object(fields), Value::Object(object)) => object.iter().all(|(key, value)| {
            fields
                .iter()
                .any(|(name, shape)| key == name && matches_shape(*shape, value))
        }),
        (Shape::Tuple(fields), Value::Array(values)) => {
            fields.len() == values.len()
                && fields
                    .iter()
                    .zip(values)
                    .all(|(shape, value)| matches_shape(*shape, value))
        }
        (Shape::List(shape), Value::Array(values)) => {
            values.iter().all(|value| matches_shape(*shape, value))
        }
        (Shape::Map(shape), Value::Object(values)) => {
            values.values().all(|value| matches_shape(*shape, value))
        }
        (Shape::Either(variants), value) => {
            variants.iter().any(|shape| matches_shape(*shape, value))
        }
        _ => false,
    }
}

impl Node {
    fn encode(
        &self,
        record: &Record,
        tables: &mut [Vec<Row>],
        row: &mut Row,
        parent: i64,
        value: Value,
    ) -> Result<()> {
        if value.is_null() {
            return Ok(());
        }
        match (self, value) {
            (Self::Scalar(index, scalar), value) => row[*index] = scalar.write(value)?,
            (Self::Object(present, fields), Value::Object(mut object)) => {
                row[*present] = Sql::Integer(1);
                for (field, node) in fields {
                    if let Some(value) = object.remove(*field) {
                        node.encode(record, tables, row, parent, value)
                            .with_context(|| format!("store field {field}"))?;
                    }
                }
                anyhow::ensure!(
                    object.is_empty(),
                    "unmapped record fields: {:?}",
                    object.keys()
                );
            }
            (Self::Tuple(present, fields), Value::Array(values)) => {
                anyhow::ensure!(fields.len() == values.len(), "incorrect record tuple arity");
                row[*present] = Sql::Integer(1);
                for (node, value) in fields.iter().zip(values) {
                    node.encode(record, tables, row, parent, value)?;
                }
            }
            (Self::Collection(present, table, node, Collection::List), Value::Array(values)) => {
                row[*present] = Sql::Integer(1);
                for (index, value) in values.into_iter().enumerate() {
                    node.encode_child(
                        record,
                        tables,
                        *table,
                        parent,
                        Sql::Integer(index.try_into()?),
                        value,
                    )?;
                }
            }
            (Self::Collection(present, table, node, Collection::Map), Value::Object(values)) => {
                row[*present] = Sql::Integer(1);
                for (key, value) in values {
                    node.encode_child(record, tables, *table, parent, Sql::Text(key), value)?;
                }
            }
            (Self::Either(tag, variants), value) => {
                let (index, (_, node)) = variants
                    .iter()
                    .enumerate()
                    .find(|(_, (shape, _))| matches_shape(*shape, &value))
                    .context("record matches no storage variant")?;
                row[*tag] = Sql::Integer(index.try_into()?);
                node.encode(record, tables, row, parent, value)?;
            }
            _ => bail!("value does not match relational record layout"),
        }
        Ok(())
    }

    fn encode_child(
        &self,
        record: &Record,
        tables: &mut [Vec<Row>],
        table: usize,
        parent: i64,
        key: Sql,
        value: Value,
    ) -> Result<()> {
        let ordinal = tables[table].len().try_into()?;
        let mut row = vec![Sql::Null; record.tables[table].columns.len()];
        row[0] = Sql::Integer(ordinal);
        row[1] = Sql::Integer(parent);
        row[2] = key;
        self.encode(record, tables, &mut row, ordinal, value)?;
        tables[table].push(row);
        Ok(())
    }

    fn decode(
        &self,
        record: &Record,
        children: &mut Children,
        read: &mut impl FnMut(&Table) -> Result<Vec<Row>>,
        row: &mut Row,
        parent: i64,
    ) -> Result<Value> {
        let result = match self {
            Self::Scalar(index, scalar) => {
                scalar.read(std::mem::replace(&mut row[*index], Sql::Null))?
            }
            Self::Object(present, fields) if row[*present] == Sql::Integer(1) => {
                let mut object = Map::new();
                for (name, node) in fields {
                    let value = node.decode(record, children, read, row, parent)?;
                    if !value.is_null() {
                        object.insert((*name).into(), value);
                    }
                }
                Value::Object(object)
            }
            Self::Tuple(present, fields) if row[*present] == Sql::Integer(1) => Value::Array(
                fields
                    .iter()
                    .map(|node| node.decode(record, children, read, row, parent))
                    .collect::<Result<_>>()?,
            ),
            Self::Collection(present, table, node, kind) if row[*present] == Sql::Integer(1) => {
                if children[*table].is_none() {
                    let mut groups = std::collections::BTreeMap::<i64, Vec<Row>>::new();
                    for row in read(&record.tables[*table])? {
                        groups.entry(integer(&row[1])?).or_default().push(row);
                    }
                    children[*table] = Some(groups);
                }
                let rows = children[*table]
                    .as_mut()
                    .and_then(|groups| groups.remove(&parent))
                    .unwrap_or_default();
                match kind {
                    Collection::List => Value::Array(
                        rows.into_iter()
                            .map(|mut row| {
                                let ordinal = integer(&row[0])?;
                                node.decode(record, children, read, &mut row, ordinal)
                            })
                            .collect::<Result<_>>()?,
                    ),
                    Collection::Map => Value::Object(
                        rows.into_iter()
                            .map(|mut row| {
                                let ordinal = integer(&row[0])?;
                                let Sql::Text(key) = std::mem::replace(&mut row[2], Sql::Null)
                                else {
                                    bail!("expected text collection key")
                                };
                                Ok((key, node.decode(record, children, read, &mut row, ordinal)?))
                            })
                            .collect::<Result<_>>()?,
                    ),
                }
            }
            Self::Either(tag, variants) if row[*tag] != Sql::Null => {
                let index = usize::try_from(integer(&row[*tag])?)?;
                variants
                    .get(index)
                    .context("unknown stored variant")?
                    .1
                    .decode(record, children, read, row, parent)?
            }
            _ => Value::Null,
        };
        Ok(result)
    }
}

type Children = [Option<std::collections::BTreeMap<i64, Vec<Row>>>];

fn integer(value: &Sql) -> Result<i64> {
    if let Sql::Integer(value) = value {
        Ok(*value)
    } else {
        bail!("expected SQL integer")
    }
}

#[cfg(test)]
mod tests {
    use super::{Record, Shape};
    use serde_json::json;

    #[test]
    fn variant_selection_checks_nested_values_before_storing_rows() {
        use Shape::{Bool, Either, List, Map, Real, Text, Tuple, I64, U64};

        let record = Record::new(
            "samples",
            Either(&[Tuple(&[I64, U64]), Map(&List(&Either(&[Bool, Real, Text])))]),
        );
        let db = rusqlite::Connection::open_in_memory().unwrap();
        for sql in record.ddl() {
            db.execute_batch(&sql).unwrap();
        }
        for value in [
            json!([i64::MIN, u64::MAX]),
            json!({"a": [true, 1.25, "missing", null], "b": []}),
        ] {
            let rows = record.encode(value.clone()).unwrap();
            record.sqlite_write(&db, "one", &rows).unwrap();
            assert_eq!(record.sqlite_read(&db, "one").unwrap(), Some(value));
        }
        for invalid in [
            json!([0]),
            json!([u64::MAX, 1]),
            json!([1, -1]),
            json!({"a": [true, {}]}),
        ] {
            let error = record.encode(invalid).err().unwrap();
            assert!(error.to_string().contains("no storage variant"));
        }
        db.execute("UPDATE samples SET value__variant='bad'", [])
            .unwrap();
        let error = record.sqlite_read(&db, "one").unwrap_err();
        assert!(error.to_string().contains("expected SQL integer"));
    }

    #[test]
    fn integer_columns_reject_lossy_or_implicitly_coerced_values() {
        for (shape, value, message) in [
            (Shape::U64, json!(-1), "expected unsigned integer"),
            (Shape::I64, json!(u64::MAX), "expected signed integer"),
            (Shape::I64, json!("12"), "does not match BIGINT"),
        ] {
            let error = Record::new("counter", shape).encode(value).err().unwrap();
            assert!(error.to_string().contains(message));
        }
    }
}
