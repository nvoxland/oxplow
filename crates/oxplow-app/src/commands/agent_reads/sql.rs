//! `sql.read/query { sql, params?, limit? }`: one read-only statement over
//! the published datasets (`v_*`), through the semantic layer's gateway
//! (the limit and the timeout are its).

use std::sync::Arc;

use oxplow_domain::{CommandError, DomainError};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::super::ops::Op;
use super::super::util::{failed, parse, schema, ServicesSlot};
use super::super::{Handler, HandlerOutput, Invocation};

/// The command its operation is declared as.
pub const SQL_QUERY: &str = "oxplow.sql.query";

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QuerySqlInput {
    /// One read-only `SELECT` or `WITH` statement over the published
    /// datasets (`v_dataset` lists them, `v_field` documents their
    /// columns). Use `?1`, `?2`, … for parameters.
    pub sql: String,
    /// Positional parameter values for `?1`, `?2`, ….
    #[serde(default)]
    pub params: Option<Vec<serde_json::Value>>,
    /// Row cap (default 500, max 10000). `truncated: true` in the result
    /// means more rows existed.
    #[serde(default)]
    pub limit: Option<u32>,
    /// Longest text cell, in characters. An agent's default is 500: a
    /// longer cell is cut, and the result's `cut` names the columns and
    /// how many cells (select just those columns, with `max_cell_chars: 0`,
    /// to read them whole). 0 cuts nothing.
    #[serde(default)]
    pub max_cell_chars: Option<u32>,
}

/// An agent's longest text cell when it names none.
const AGENT_CELL_CHARS: usize = 500;

/// Cut every text cell over `max` characters in `result` (a JSON
/// `SqlQueryResult`), and add `cut: { maxCellChars, columns: [name],
/// cells }` when any was cut.
fn cut_cells(result: &mut serde_json::Value, max: usize) {
    use serde_json::Value;
    let names: Vec<String> = result["columns"]
        .as_array()
        .map(|c| {
            c.iter()
                .filter_map(|c| c.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    let mut cut_columns = std::collections::BTreeSet::new();
    let mut cells = 0usize;
    if let Some(rows) = result["rows"].as_array_mut() {
        for row in rows {
            let Some(row) = row.as_array_mut() else {
                continue;
            };
            for (i, cell) in row.iter_mut().enumerate() {
                let Value::String(text) = cell else { continue };
                let n = text.chars().count();
                if n > max {
                    let head: String = text.chars().take(max).collect();
                    *text = format!("{head}… cut: {} more characters", n - max);
                    cut_columns.insert(names.get(i).cloned().unwrap_or_else(|| i.to_string()));
                    cells += 1;
                }
            }
        }
    }
    if cells > 0 {
        result["cut"] = serde_json::json!({
            "maxCellChars": max,
            "columns": cut_columns,
            "cells": cells,
        });
    }
}

pub fn ops(services: ServicesSlot) -> Vec<Op> {
    vec![Op::new(
        "sql.read",
        "query",
        schema::<QuerySqlInput>(),
        false,
        Handler::External(Arc::new(move |invocation: Invocation, input| {
            let services = services.clone();
            Box::pin(async move {
                let QuerySqlInput {
                    sql,
                    params,
                    limit,
                    max_cell_chars,
                } = parse(input)?;
                // A page's loader reads whole cells; an agent's own
                // reading is slim unless it asks.
                let max_cell = match max_cell_chars {
                    Some(0) => None,
                    Some(n) => Some(n as usize),
                    None if matches!(invocation.actor(), oxplow_domain::Actor::Agent { .. }) => {
                        Some(AGENT_CELL_CHARS)
                    }
                    None => None,
                };
                let svc = services.get()?;
                let out = svc
                    .sql
                    .clone()
                    .query_sql(
                        &sql,
                        params
                            .unwrap_or_default()
                            .into_iter()
                            .map(Into::into)
                            .collect(),
                        limit.map(|l| l as usize),
                    )
                    .await
                    .map_err(|e| match e {
                        DomainError::Invalid(message) => CommandError::Invalid {
                            field: Some("/sql".into()),
                            message,
                        },
                        other => failed(other),
                    })?;
                let mut result = serde_json::to_value(out).map_err(failed)?;
                if let Some(max) = max_cell {
                    cut_cells(&mut result, max);
                }
                Ok(HandlerOutput {
                    result,
                    ..HandlerOutput::default()
                })
            })
        })),
    )
    .returns::<oxplow_db::SqlQueryResult>()]
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxplow_domain::Actor;
    use serde_json::json;

    fn anonymous() -> Actor {
        Actor::Agent {
            session_id: None,
            thread_id: None,
            stream_id: None,
        }
    }

    /// A dataset reads through the bus with bound params and a row cap,
    /// leaving no record; a write or a physical table is refused as
    /// invalid.
    #[tokio::test]
    async fn a_dataset_queries_through_the_bus() {
        let dir = tempfile::tempdir().unwrap();
        crate::test_fixtures::init_git_repo(dir.path());
        let svc = crate::Services::in_memory(dir.path()).await.unwrap();
        let out = svc
            .commands
            .run(
                &anonymous(),
                SQL_QUERY,
                json!({ "sql": "SELECT view FROM v_dataset WHERE view = ?1", "params": ["v_thread"], "limit": 5 }),
                false,
            )
            .await
            .unwrap();
        assert_eq!(out.result["columns"], json!(["view"]));
        assert_eq!(out.result["rows"], json!([["v_thread"]]));
        assert!(out.command_run_id.is_none(), "a read leaves no record");

        let err = svc
            .commands
            .run(
                &anonymous(),
                SQL_QUERY,
                json!({ "sql": "DELETE FROM threads" }),
                false,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, CommandError::Invalid { .. }), "{err:?}");
    }

    /// An agent's wide cells are cut and named; it can ask for them whole.
    #[tokio::test]
    async fn an_agents_long_cells_are_cut_and_named() {
        let dir = tempfile::tempdir().unwrap();
        crate::test_fixtures::init_git_repo(dir.path());
        let svc = crate::Services::in_memory(dir.path()).await.unwrap();
        let sql = "SELECT view, replace(hex(zeroblob(1000)), '0', 'x') AS big FROM v_dataset WHERE view = 'v_thread'";
        let slim = svc
            .commands
            .run(&anonymous(), SQL_QUERY, json!({ "sql": sql }), false)
            .await
            .unwrap()
            .result;
        let cell = slim["rows"][0][1].as_str().unwrap();
        assert!(cell.ends_with("… cut: 1500 more characters"), "{cell}");
        assert_eq!(slim["rows"][0][0], json!("v_thread"));
        assert_eq!(
            slim["cut"],
            json!({ "maxCellChars": 500, "columns": ["big"], "cells": 1 })
        );
        let whole = svc
            .commands
            .run(
                &anonymous(),
                SQL_QUERY,
                json!({ "sql": sql, "max_cell_chars": 0 }),
                false,
            )
            .await
            .unwrap()
            .result;
        assert_eq!(whole["rows"][0][1].as_str().unwrap().len(), 2000);
        assert!(whole.get("cut").is_none());
        let user = svc
            .commands
            .run(&Actor::Human, SQL_QUERY, json!({ "sql": sql }), false)
            .await
            .unwrap()
            .result;
        assert_eq!(user["rows"][0][1].as_str().unwrap().len(), 2000);
    }
}
