//! A page's actions, run by the open run they were pressed on. A whole-page
//! action binds the run's params; a node's row action runs on a row the
//! run holds (the presser names it; the server checks it is one of the
//! node's rows); a holds-one-row action on its node's one row. Each runs
//! through the bus as the page acting for whoever pressed it, with the
//! checks a viz's action passes (`viz_actions::prepare_resolved`).

use std::collections::BTreeMap;

use oxplow_db::SqlCell;
use oxplow_domain::{Actor, CommandError, CommandOutcome};
use serde_json::Value;

use super::open_runs::PageRuns;
use super::runner::PageRun;
use super::text::{node, node_run};
use crate::viz_actions::{prepare_resolved, Drop};

/// One press of a page's action.
pub struct PageActionCall {
    /// The open run it was pressed on.
    pub run_id: String,
    /// The node whose action it is; `None` for a whole-page action. An
    /// embedded page's node is `<embed id>/<node id>`.
    pub node: Option<String>,
    pub action: String,
    /// For a row action, the row it was pressed on (column → value).
    pub row: Option<BTreeMap<String, SqlCell>>,
    /// For a form action, what the person filled in.
    pub input: Option<Value>,
    /// For a drag action, where the row landed.
    pub drop: Option<Drop>,
    /// For an action with `options_from`, the `value` of the option
    /// pressed.
    pub option: Option<String>,
    pub on_behalf_of: Actor,
    pub confirmed: bool,
    /// The device and page load the press came from, if any.
    pub caller: Option<oxplow_domain::Caller>,
}

fn invalid(field: &str, message: String) -> CommandError {
    CommandError::Invalid {
        field: Some(field.into()),
        message,
    }
}

/// The run (an embedded one for `<embed>/<node>`) that holds `node`, and
/// the node's own id in it.
fn locate<'r>(run: &'r PageRun, path: &'r str) -> Option<(&'r PageRun, &'r str)> {
    match path.split_once('/') {
        None => Some((run, path)),
        Some((embed, rest)) => {
            let child = find_embed(&run.tree, embed)
                .or_else(|| run.rail.as_ref().and_then(|r| find_embed(r, embed)))?;
            locate(child, rest)
        }
    }
}

fn find_embed<'r>(at: &'r super::runner::RunNode, id: &str) -> Option<&'r PageRun> {
    if at.id == id {
        return at.embed.as_deref();
    }
    at.children.iter().find_map(|c| find_embed(c, id))
}

/// The embedded run an embed node at `path` holds (`<embed>`, or
/// `<embed>/<embed>` inside one); `None` when `path` names any other node.
fn embedded<'r>(run: &'r PageRun, path: &'r str) -> Option<&'r PageRun> {
    let (holder, id) = match path.rsplit_once('/') {
        None => (run, path),
        Some((outer, id)) => (locate(run, outer).and_then(|(h, i)| embedded_at(h, i))?, id),
    };
    embedded_at(holder, id)
}

fn embedded_at<'r>(run: &'r PageRun, id: &str) -> Option<&'r PageRun> {
    find_embed(&run.tree, id).or_else(|| run.rail.as_ref().and_then(|r| find_embed(r, id)))
}

/// The row a whole-page action `action` reads, when it reads one: the
/// page's first loader's one row.
fn page_row(
    run: &PageRun,
    action: &str,
) -> Result<Option<BTreeMap<String, SqlCell>>, CommandError> {
    let reads_row = run.page.actions.iter().any(|a| a.id == action && a.one_row);
    if !reads_row {
        return Ok(None);
    }
    let first = run
        .page
        .first_loader()
        .and_then(|l| run.loaders.get(&l.name))
        .map(|l| &l.result);
    match first.map(|r| (r, r.rows.as_slice())) {
        Some((r, [only])) => Ok(Some(
            r.columns
                .iter()
                .cloned()
                .zip(only.iter().cloned())
                .collect(),
        )),
        Some((_, rows)) => Err(invalid(
            "/action",
            format!(
                "`{action}` reads the page's row, but its first loader has {} rows",
                rows.len()
            ),
        )),
        None => Err(invalid(
            "/action",
            format!("`{action}` reads the page's row, but it has no loader"),
        )),
    }
}

/// Run `call`'s action.
pub async fn run_page_action(
    svc: &crate::Services,
    runs: &PageRuns,
    call: PageActionCall,
) -> Result<CommandOutcome, CommandError> {
    let run = runs
        .pressable(&call.run_id)
        .map_err(|why| invalid("/runId", why))?;
    // A whole-page action: the page's own, or an embedded page's named by
    // its embed node.
    let whole = match &call.node {
        None => Some(&run),
        Some(path) => embedded(&run, path),
    };
    let prepared = match (&call.node, whole) {
        (_, Some(target)) => {
            // A one-row action runs on the row the server holds; a window
            // names the row it drew, and the press is refused when the run
            // holds another now.
            let held = page_row(target, &call.action)?;
            let row = match (&call.row, held) {
                (None, held) => held,
                (Some(given), Some(held)) => Some(
                    held_row(vec![held], given)
                        .map_err(|why| invalid("/row", format!("{why} the page holds now")))?,
                ),
                (Some(_), None) => {
                    return Err(invalid(
                        "/row",
                        format!("`{}` runs on the whole page, not a row", call.action),
                    ))
                }
            };
            if call.option.is_some() {
                return Err(invalid(
                    "/option",
                    format!(
                        "`{}` takes no option: only a row action has them",
                        call.action
                    ),
                ));
            }
            prepare_resolved(
                &target.page.id,
                &target.page.actions,
                &target.page.id,
                &call.action,
                &target.params,
                row.as_ref(),
                call.input,
                call.drop,
                None,
                call.on_behalf_of,
                call.confirmed,
            )?
        }
        (None, None) => unreachable!("no node is the page itself"),
        (Some(path), None) => {
            let (holder, id) = locate(&run, path)
                .ok_or_else(|| invalid("/node", format!("no node `{path}` in this run")))?;
            let def = node(&holder.page, id)
                .ok_or_else(|| invalid("/node", format!("no node `{path}` in this run")))?;
            let viz_run = node_run(holder, def)
                .ok_or_else(|| invalid("/node", format!("node `{path}` has no actions")))?;
            let action = viz_run
                .config
                .actions
                .iter()
                .find(|a| a.id == call.action)
                .ok_or_else(|| {
                    invalid(
                        "/action",
                        format!("node `{path}` has no action `{}`", call.action),
                    )
                })?;
            let columns = &viz_run.result.columns;
            let as_map = |row: &Vec<SqlCell>| -> BTreeMap<String, SqlCell> {
                columns.iter().cloned().zip(row.iter().cloned()).collect()
            };
            let row =
                if action.one_row {
                    match viz_run.result.rows.as_slice() {
                        [only] => Some(match &call.row {
                            // The row the window drew must be the one held.
                            Some(given) => held_row(vec![as_map(only)], given).map_err(|why| {
                                invalid("/row", format!("{why} of node `{path}`'s rows now"))
                            })?,
                            None => as_map(only),
                        }),
                        rows => {
                            return Err(invalid(
                                "/node",
                                format!(
                                    "node `{path}` has {} rows; `{}` needs one",
                                    rows.len(),
                                    call.action
                                ),
                            ))
                        }
                    }
                } else if let Some(given) = &call.row {
                    // The row must be one the run holds, matched on the
                    // columns the presser named.
                    let rows: Vec<_> = viz_run.result.rows.iter().map(as_map).collect();
                    Some(held_row(rows, given).map_err(|why| {
                        invalid("/row", format!("{why} of node `{path}`'s rows now"))
                    })?)
                } else {
                    None
                };
            let option = pressed_option(holder, action, call.option.as_deref())?;
            let actor = format!("{}#{id}", holder.page.id);
            prepare_resolved(
                &viz_run.config.id,
                &viz_run.config.actions,
                &actor,
                &call.action,
                &holder.params,
                row.as_ref(),
                call.input,
                call.drop,
                option,
                call.on_behalf_of,
                call.confirmed,
            )?
        }
    };
    prepared.run(svc, call.caller.as_ref()).await
}

/// The option an action with `options_from` was pressed with: that row of
/// the run's loader whose `value` is `pressed` (its `value`, `label`,
/// `group`), so `{{option.*}}` binds what the page offered and nothing
/// else. `None` for an action with no options; an option for one without,
/// a missing one, or one the loader doesn't hold, is refused at `/option`.
fn pressed_option(
    run: &PageRun,
    action: &crate::pages::spec::PageAction,
    pressed: Option<&str>,
) -> Result<Option<BTreeMap<String, SqlCell>>, CommandError> {
    let (loader, pressed) = match (&action.options_from, pressed) {
        (None, None) => return Ok(None),
        (None, Some(_)) => {
            return Err(invalid(
                "/option",
                format!("`{}` takes no option (it has no `options_from`)", action.id),
            ))
        }
        (Some(_), None) => {
            return Err(invalid(
                "/option",
                format!("`{}` runs with one of its options: say which", action.id),
            ))
        }
        (Some(loader), Some(pressed)) => (loader, pressed),
    };
    let result = &run
        .loaders
        .get(loader)
        .ok_or_else(|| invalid("/option", format!("loader `{loader}` didn't run")))?
        .result;
    result
        .rows
        .iter()
        .map(|r| -> BTreeMap<String, SqlCell> {
            result
                .columns
                .iter()
                .cloned()
                .zip(r.iter().cloned())
                .collect()
        })
        .find(|r| matches!(r.get("value"), Some(SqlCell::Text(v)) if v == pressed))
        .map(Some)
        .ok_or_else(|| {
            invalid(
                "/option",
                format!("`{pressed}` isn't one of `{}`'s options now", action.id),
            )
        })
}

/// The rows a form's choice or object field reads: `source` is a page
/// file (`<extension>/<slug>`, its default loader, `…#<loader>`, or the
/// form's own page's loader), run with the form's params it declares and
/// the view of the run the form is opened from (its stream, thread, device)
/// (`pages::options::source_rows`: only that loader's chain).
async fn page_rows(
    svc: &crate::Services,
    source: &str,
    params: &BTreeMap<String, SqlCell>,
    ctx: &crate::pages::spec::ViewContext,
    viewer: &Actor,
    reader: Option<&str>,
) -> Result<oxplow_db::SqlQueryResult, CommandError> {
    super::options::source_rows(svc, source, params, ctx, viewer, reader)
        .await
        .map_err(|e| invalid("/source", e.to_string()))
}

/// What a form's sources read: each choice field's choices (and which of
/// them are suggestions only), each object field's children, and what they
/// read.
struct FormSources {
    choices: BTreeMap<String, Vec<crate::viz_actions::Choice>>,
    open_choices: Vec<String>,
    subfields: BTreeMap<String, Vec<crate::viz_actions::Subfield>>,
    reads: oxplow_db::Reads,
}

/// Each choice field's choices and each object field's children, from the
/// pages they name. A choice source's own `params` are bound over the
/// form's params and, for a row form, its `row`.
async fn form_sources(
    svc: &crate::Services,
    choices: &BTreeMap<String, crate::pages::spec::ChoiceSource>,
    fields: &[crate::pages::spec::FormField],
    params: &BTreeMap<String, SqlCell>,
    row: Option<&BTreeMap<String, SqlCell>>,
    ctx: &crate::pages::spec::ViewContext,
    reader: Option<&str>,
) -> Result<FormSources, CommandError> {
    // A form is a person's: its sources read as one.
    let viewer = &Actor::Human;
    let mut out_choices = BTreeMap::new();
    let mut open_choices = Vec::new();
    for (field, source) in choices {
        let mut bound = params.clone();
        if let Some(own) = source.params() {
            let own = serde_json::Value::Object(own.clone().into_iter().collect());
            let own = crate::viz_actions::bind_input(&own, params, row, None, None)?;
            for (name, value) in own.as_object().into_iter().flatten() {
                bound.insert(name.clone(), json_cell(value));
            }
        }
        let rows = page_rows(svc, source.from(), &bound, ctx, viewer, reader).await?;
        out_choices.insert(
            field.clone(),
            crate::viz_actions::choices_from(&rows, field, source.from())?,
        );
        if source.open() {
            open_choices.push(field.clone());
        }
    }
    let mut subfields = BTreeMap::new();
    let mut reads = Vec::new();
    for field in fields {
        let Some(source) = field.from() else { continue };
        let rows = page_rows(svc, source, params, ctx, viewer, reader).await?;
        reads.push(rows.reads.clone());
        subfields.insert(
            field.name().to_string(),
            crate::viz_actions::subfields_from(&rows, field.name(), source)?,
        );
    }
    Ok(FormSources {
        choices: out_choices,
        open_choices,
        subfields,
        reads: oxplow_db::Reads::union(&reads),
    })
}

/// A bound param's JSON as the cell a loader reads.
fn json_cell(value: &serde_json::Value) -> SqlCell {
    match value {
        serde_json::Value::Null => SqlCell::Null(()),
        serde_json::Value::Bool(b) => SqlCell::Int(i64::from(*b)),
        serde_json::Value::Number(n) => n
            .as_i64()
            .map(SqlCell::Int)
            .or_else(|| n.as_f64().map(SqlCell::Real))
            .unwrap_or_else(|| SqlCell::Text(n.to_string())),
        serde_json::Value::String(t) => SqlCell::Text(t.clone()),
        other => SqlCell::Text(other.to_string()),
    }
}

/// The form node `node` of open run `run_id` (a `form` viz): its command,
/// its defaults (params bound) under its loader's first row, its choices
/// and object fields read from the pages they name.
pub async fn page_form(
    svc: &crate::Services,
    runs: &PageRuns,
    run_id: &str,
    node_path: &str,
) -> Result<crate::viz_actions::FormStart, CommandError> {
    let run = runs
        .pressable(run_id)
        .map_err(|why| invalid("/runId", why))?;
    let ctx = runs.context(run_id).unwrap_or_default();
    let (holder, id) = locate(&run, node_path)
        .ok_or_else(|| invalid("/node", format!("no node `{node_path}`")))?;
    let def =
        node(&holder.page, id).ok_or_else(|| invalid("/node", format!("no node `{node_path}`")))?;
    let viz_run = node_run(holder, def)
        .ok_or_else(|| invalid("/node", format!("`{node_path}` isn't a viz")))?;
    let form = match (&viz_run.config.viz, &viz_run.config.form) {
        (crate::pages::spec::Viz::Form, Some(f)) => f.clone(),
        _ => return Err(invalid("/node", format!("node `{node_path}` isn't a form"))),
    };
    let name = form.command.clone().unwrap_or_default();
    let command = svc
        .commands
        .spec(&name)
        .ok_or_else(|| CommandError::Unknown { name: name.clone() })?;
    let mut values = match form.defaults.as_ref() {
        Some(d) => match crate::viz_actions::bind_input(d, &holder.params, None, None, None)? {
            Value::Object(m) => m,
            _ => serde_json::Map::new(),
        },
        None => serde_json::Map::new(),
    };
    if let Some(row) = viz_run.result.rows.first() {
        for (col, cell) in viz_run.result.columns.iter().zip(row) {
            if *cell != SqlCell::Null(()) {
                values.insert(
                    col.clone(),
                    serde_json::to_value(cell).unwrap_or(Value::Null),
                );
            }
        }
    }
    for field in form.fields.iter().flatten().filter(|f| f.from().is_some()) {
        if let Some(Value::String(text)) = values.get(field.name()) {
            if let Ok(object @ Value::Object(_)) = serde_json::from_str::<Value>(text) {
                values.insert(field.name().to_string(), object);
            }
        }
    }
    for field in form.fields.iter().flatten().filter(|f| f.secret()) {
        let kept = command
            .unrecorded
            .iter()
            .any(|k| k == field.name() || k == "*");
        if !kept {
            return Err(invalid(
                "/node",
                format!(
                    "`{}` is secret but `{}` records it: the command must declare it `unrecorded`",
                    field.name(),
                    command.id
                ),
            ));
        }
        values.remove(field.name());
    }
    let sources = form_sources(
        svc,
        &form.choices,
        form.fields.as_deref().unwrap_or_default(),
        &holder.params,
        None,
        &ctx,
        holder.page.reader(),
    )
    .await?;
    Ok(crate::viz_actions::FormStart {
        command,
        values: Value::Object(values),
        fixed: form.fixed,
        fields: form.fields,
        choices: sources.choices,
        open_choices: sources.open_choices,
        subfields: sources.subfields,
        reads: sources.reads,
    })
}

/// A form node is submitted: its command runs as the page for whoever
/// submitted, the form's defaults under what they filled in.
#[allow(clippy::too_many_arguments)]
pub async fn submit_page_form(
    svc: &crate::Services,
    runs: &PageRuns,
    run_id: &str,
    node_path: &str,
    input: Value,
    on_behalf_of: Actor,
    confirmed: bool,
    caller: Option<&oxplow_domain::Caller>,
) -> Result<CommandOutcome, CommandError> {
    let run = runs
        .pressable(run_id)
        .map_err(|why| invalid("/runId", why))?;
    let (holder, id) = locate(&run, node_path)
        .ok_or_else(|| invalid("/node", format!("no node `{node_path}`")))?;
    let def =
        node(&holder.page, id).ok_or_else(|| invalid("/node", format!("no node `{node_path}`")))?;
    let viz_run = node_run(holder, def)
        .ok_or_else(|| invalid("/node", format!("`{node_path}` isn't a viz")))?;
    let form = match (&viz_run.config.viz, &viz_run.config.form) {
        (crate::pages::spec::Viz::Form, Some(f)) => f.clone(),
        _ => return Err(invalid("/node", format!("node `{node_path}` isn't a form"))),
    };
    let defaults = match form.defaults.as_ref() {
        Some(d) => crate::viz_actions::bind_input(d, &holder.params, None, None, None)?,
        None => Value::Object(serde_json::Map::new()),
    };
    let merged = crate::viz_actions::filled(defaults, input, &form.fixed)?;
    svc.commands
        .run_in(
            &crate::viz_actions::pressed_run(
                Actor::Page {
                    page_id: format!("{}#{id}", holder.page.id),
                    on_behalf_of: Box::new(on_behalf_of),
                },
                caller,
            ),
            &form.command.unwrap_or_default(),
            merged,
            confirmed,
        )
        .await
}

/// The form a form action (`form: true`) opens: its command, its input
/// bound (params, and the row it is pressed on) as the starting values, its
/// `fixed` fields and its choices.
pub async fn page_action_form(
    svc: &crate::Services,
    runs: &PageRuns,
    run_id: &str,
    node_path: Option<&str>,
    action_id: &str,
    row: Option<BTreeMap<String, SqlCell>>,
) -> Result<crate::viz_actions::FormStart, CommandError> {
    let run = runs
        .pressable(run_id)
        .map_err(|why| invalid("/runId", why))?;
    let ctx = runs.context(run_id).unwrap_or_default();
    let (actions, params, rows, reader): (
        Vec<crate::pages::spec::PageAction>,
        BTreeMap<String, SqlCell>,
        Option<oxplow_db::SqlQueryResult>,
        Option<String>,
    ) = match (
        node_path,
        node_path.map_or(Some(&run), |p| embedded(&run, p)),
    ) {
        (_, Some(target)) => {
            // A whole-page form action starts from the page's row, when it
            // reads one. The window names the row it drew, which must be the
            // one held, as its press must (`run_page_action`).
            let one = match (page_row(target, action_id)?, &row) {
                (Some(held), Some(given)) => Some(
                    held_row(vec![held], given)
                        .map_err(|why| invalid("/row", format!("{why} the page holds now")))?,
                ),
                (one, _) => one,
            };
            if one.is_some() {
                let action = target
                    .page
                    .actions
                    .iter()
                    .find(|a| a.id == action_id && a.form)
                    .cloned()
                    .ok_or_else(|| invalid("/action", format!("no form action `{action_id}`")))?;
                return form_start(
                    svc,
                    action,
                    &target.params,
                    one.as_ref(),
                    &ctx,
                    target.page.reader(),
                )
                .await;
            }
            (
                target.page.actions.clone(),
                target.params.clone(),
                None,
                target.page.reader().map(str::to_string),
            )
        }
        (None, None) => unreachable!("no node is the page itself"),
        (Some(path), None) => {
            let (holder, id) =
                locate(&run, path).ok_or_else(|| invalid("/node", format!("no node `{path}`")))?;
            let def = node(&holder.page, id)
                .ok_or_else(|| invalid("/node", format!("no node `{path}`")))?;
            let viz_run = node_run(holder, def)
                .ok_or_else(|| invalid("/node", format!("`{path}` has no actions")))?;
            (
                viz_run.config.actions,
                holder.params.clone(),
                Some(viz_run.result),
                holder.page.reader().map(str::to_string),
            )
        }
    };
    let action = actions
        .iter()
        .find(|a| a.id == action_id && a.form)
        .cloned()
        .ok_or_else(|| invalid("/action", format!("no form action `{action_id}`")))?;
    // A one-row action reads its node's one row, which the server holds.
    let one_row = match (&row, &rows) {
        (None, Some(result)) if action.one_row => match result.rows.as_slice() {
            [only] => Some(
                result
                    .columns
                    .iter()
                    .cloned()
                    .zip(only.iter().cloned())
                    .collect::<BTreeMap<_, _>>(),
            ),
            rows => {
                return Err(invalid(
                    "/action",
                    format!(
                        "`{action_id}` runs on its node's one row, but it has {}",
                        rows.len()
                    ),
                ))
            }
        },
        _ => None,
    };
    if one_row.is_some() {
        return form_start(
            svc,
            action,
            &params,
            one_row.as_ref(),
            &ctx,
            reader.as_deref(),
        )
        .await;
    }
    // A row the presser names must be one the run holds.
    let row = match (row, rows) {
        (Some(given), Some(result)) => {
            let rows = result.rows.iter().map(|r| {
                result
                    .columns
                    .iter()
                    .cloned()
                    .zip(r.iter().cloned())
                    .collect::<BTreeMap<_, _>>()
            });
            Some(
                held_row(rows.collect(), &given)
                    .map_err(|why| invalid("/row", format!("{why} the page holds now")))?,
            )
        }
        (Some(_), None) => {
            return Err(invalid(
                "/row",
                format!("`{action_id}` runs on the whole page"),
            ))
        }
        (None, _) => None,
    };
    form_start(svc, action, &params, row.as_ref(), &ctx, reader.as_deref()).await
}

/// A form action's form: its input bound over `params` and `row`, its
/// choices read.
async fn form_start(
    svc: &crate::Services,
    action: crate::pages::spec::PageAction,
    params: &BTreeMap<String, SqlCell>,
    row: Option<&BTreeMap<String, SqlCell>>,
    ctx: &crate::pages::spec::ViewContext,
    reader: Option<&str>,
) -> Result<crate::viz_actions::FormStart, CommandError> {
    let values = crate::viz_actions::bind_input(&action.input, params, row, None, None)?;
    let sources = form_sources(svc, &action.choices, &[], params, row, ctx, reader).await?;
    let name = action
        .command
        .clone()
        .ok_or_else(|| invalid("/action", format!("`{}` runs no command", action.id)))?;
    let command = svc
        .commands
        .spec(&name)
        .ok_or_else(|| CommandError::Unknown { name })?;
    Ok(crate::viz_actions::FormStart {
        command,
        values,
        fixed: action.fixed,
        fields: (!action.fields.is_empty()).then_some(action.fields),
        choices: sources.choices,
        open_choices: sources.open_choices,
        subfields: BTreeMap::new(),
        reads: oxplow_db::Reads::default(),
    })
}

/// The one row of `rows` a press names by `given`'s columns. A cell matches
/// by value, a whole-number REAL as the integer it is (a window's JSON
/// writes `2.0` as `2`). An empty `given` names no row; one that matches
/// different rows is ambiguous. Err is why, to finish "… of the rows".
fn held_row(
    rows: Vec<BTreeMap<String, SqlCell>>,
    given: &BTreeMap<String, SqlCell>,
) -> Result<BTreeMap<String, SqlCell>, String> {
    if given.is_empty() {
        return Err("the press names no row: give the row's columns, not one".into());
    }
    let same = |a: &SqlCell, b: &SqlCell| match (a, b) {
        (SqlCell::Int(i), SqlCell::Real(f)) | (SqlCell::Real(f), SqlCell::Int(i)) => {
            *f == *i as f64
        }
        _ => a == b,
    };
    let mut held = rows.into_iter().filter(|r| {
        given
            .iter()
            .all(|(k, v)| r.get(k).is_some_and(|c| same(c, v)))
    });
    let Some(first) = held.next() else {
        return Err("that row isn't one".into());
    };
    if held.any(|other| other != first) {
        return Err("that row matches more than one".into());
    }
    Ok(first)
}
