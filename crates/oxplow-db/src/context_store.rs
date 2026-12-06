//! Context baskets (`context_item`, `context_basket`; V47, V48): pages and
//! pieces of text the person collected for agents. Each item is in one
//! basket: a thread's own (shown as "This Thread") or a named basket of the
//! project, collected into from any stream. A thread's next prompt carries
//! one basket: its own, or the named basket set to go next for it (Send
//! Next); then it deletes what it carried and the choice goes back to This
//! Thread (`oxplow_app::agent_context`). Read through `v_context_item` and
//! `v_context_basket`; every write is an `oxplow.context.*` command over
//! these `_tx` cores.

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use oxplow_domain::{DomainError, ThreadId, Timestamp};

use crate::database::{map_sql_err, ts_to_string};

/// What the thread's own basket is called, so no named basket may be.
pub const THREAD_BASKET: &str = "This Thread";
/// The longest a basket's name may be.
pub const NAME_MAX: usize = 60;

/// What an item is: a page, by its canonical URI, or a piece of text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextKind {
    Page,
    Text,
}

impl ContextKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Page => "page",
            Self::Text => "text",
        }
    }

    fn parse(s: &str) -> Self {
        if s == "text" {
            Self::Text
        } else {
            Self::Page
        }
    }
}

/// The basket an item is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Basket {
    /// The thread's own.
    Thread(ThreadId),
    /// A named basket (`context_basket.id`).
    Named(i64),
}

impl Basket {
    fn columns(self) -> (Option<i64>, Option<i64>) {
        match self {
            Self::Thread(t) => (Some(t.value()), None),
            Self::Named(b) => (None, Some(b)),
        }
    }
}

/// One collected item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextItem {
    pub id: i64,
    /// The thread whose own basket it is in, or
    pub thread_id: Option<i64>,
    /// the named basket it is in.
    pub basket_id: Option<i64>,
    /// The stream it was collected in, when known.
    pub stream_id: Option<i64>,
    pub kind: ContextKind,
    /// The page (a `page` item), or where the text came from.
    pub source_uri: Option<String>,
    pub label: Option<String>,
    pub text: Option<String>,
    /// The lines around `text`, when where it came from has no lines to
    /// read back (a terminal).
    pub around: Option<String>,
    /// What the person wants done about it, in their words.
    pub note: Option<String>,
    pub added_at: String,
    /// When Put Back returned it to the thread's own basket, held: the
    /// thread's next prompt doesn't carry it until Send Next on This Thread
    /// ([`release_held_tx`]). None: not held.
    pub held_at: Option<String>,
}

impl ContextItem {
    /// The basket it is in.
    pub fn basket(&self) -> Basket {
        match (self.thread_id, self.basket_id) {
            (Some(t), _) => Basket::Thread(ThreadId::new(t)),
            (None, Some(b)) => Basket::Named(b),
            // The table's CHECK keeps an item in exactly one.
            (None, None) => unreachable!("a context item is in a basket"),
        }
    }
}

/// What a new item holds, before it has an id.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NewItem {
    pub stream_id: Option<i64>,
    pub source_uri: Option<String>,
    pub label: Option<String>,
    pub text: Option<String>,
    pub around: Option<String>,
    pub note: Option<String>,
}

impl NewItem {
    /// What `item` holds, to put it back.
    pub fn of(item: &ContextItem) -> Self {
        Self {
            stream_id: item.stream_id,
            source_uri: item.source_uri.clone(),
            label: item.label.clone(),
            text: item.text.clone(),
            around: item.around.clone(),
            note: item.note.clone(),
        }
    }
}

/// A named basket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamedBasket {
    pub id: i64,
    pub name: String,
    /// The thread whose next prompt carries it instead of the thread's own
    /// basket (Send Next), if any.
    pub next_thread_id: Option<i64>,
    pub created_at: String,
}

/// The stream an item was collected in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemStream {
    pub id: i64,
    pub title: String,
    pub branch: String,
}

/// An item a thread's next prompt would carry, with the named basket it is
/// in (none: the thread's own) and the stream it was collected in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitingItem {
    pub item: ContextItem,
    pub basket: Option<String>,
    pub stream: Option<ItemStream>,
}

fn row_to_item(row: &rusqlite::Row<'_>) -> rusqlite::Result<ContextItem> {
    let kind: String = row.get("kind")?;
    Ok(ContextItem {
        id: row.get("id")?,
        thread_id: row.get("thread_id")?,
        basket_id: row.get("basket_id")?,
        stream_id: row.get("stream_id")?,
        kind: ContextKind::parse(&kind),
        source_uri: row.get("source_uri")?,
        label: row.get("label")?,
        text: row.get("text")?,
        around: row.get("around")?,
        note: row.get("note")?,
        added_at: row.get("added_at")?,
        held_at: row.get("held_at")?,
    })
}

fn row_to_basket(row: &rusqlite::Row<'_>) -> rusqlite::Result<NamedBasket> {
    Ok(NamedBasket {
        id: row.get("id")?,
        name: row.get("name")?,
        next_thread_id: row.get("next_thread_id")?,
        created_at: row.get("created_at")?,
    })
}

/// Add an item to `basket`: a page when it has only a `source_uri`, a piece
/// of text when it has `text`. Its id.
pub fn add_tx(conn: &Connection, basket: Basket, item: &NewItem) -> Result<i64, DomainError> {
    insert_tx(conn, basket, item, &ts_to_string(Timestamp::now()))
}

/// [`add_tx`] at `added_at`, and as item `id` when given: what an undo of a
/// removal uses, so the item keeps the time it was first added (and its
/// place in the order) and its id, the one an earlier undo names. An id is
/// never reused (`AUTOINCREMENT`), so it is free unless the item is back.
pub fn add_at_tx(
    conn: &Connection,
    basket: Basket,
    item: &NewItem,
    added_at: &str,
    id: Option<i64>,
) -> Result<i64, DomainError> {
    let made = insert_tx(conn, basket, item, added_at)?;
    match id {
        Some(id) if id != made => {
            conn.execute(
                "UPDATE context_item SET id = ?1 WHERE id = ?2",
                params![id, made],
            )
            .map_err(map_sql_err)?;
            Ok(id)
        }
        _ => Ok(made),
    }
}

/// [`add_tx`] with the time it was added (Put Back keeps the first one).
fn insert_tx(
    conn: &Connection,
    basket: Basket,
    item: &NewItem,
    added_at: &str,
) -> Result<i64, DomainError> {
    let kind = match (&item.source_uri, &item.text) {
        (_, Some(t)) if !t.trim().is_empty() => ContextKind::Text,
        (Some(u), None) if !u.trim().is_empty() => ContextKind::Page,
        _ => {
            return Err(DomainError::Invalid(
                "a context item is a page (`source_uri`) or a piece of text (`text`)".into(),
            ))
        }
    };
    let (thread_id, basket_id) = basket.columns();
    conn.execute(
        "INSERT INTO context_item (thread_id, basket_id, stream_id, kind, source_uri, label, text, around, note, added_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            thread_id,
            basket_id,
            item.stream_id,
            kind.as_str(),
            item.source_uri,
            item.label,
            item.text,
            item.around,
            item.note,
            added_at
        ],
    )
    .map_err(map_sql_err)?;
    Ok(conn.last_insert_rowid())
}

/// The item `id`, if it exists.
pub fn get_tx(conn: &Connection, id: i64) -> Result<Option<ContextItem>, DomainError> {
    conn.query_row(
        "SELECT * FROM context_item WHERE id = ?1",
        params![id],
        row_to_item,
    )
    .optional()
    .map_err(map_sql_err)
}

/// Take item `id` out of its basket; what it was, if it was there.
pub fn remove_tx(conn: &Connection, id: i64) -> Result<Option<ContextItem>, DomainError> {
    let before = get_tx(conn, id)?;
    conn.execute("DELETE FROM context_item WHERE id = ?1", params![id])
        .map_err(map_sql_err)?;
    Ok(before)
}

/// Set or clear (`None`) the note of item `id`; what the item was, `None`
/// when there is no such item.
pub fn set_note_tx(
    conn: &Connection,
    id: i64,
    note: Option<&str>,
) -> Result<Option<ContextItem>, DomainError> {
    let Some(before) = get_tx(conn, id)? else {
        return Ok(None);
    };
    conn.execute(
        "UPDATE context_item SET note = ?2 WHERE id = ?1",
        params![id, note],
    )
    .map_err(map_sql_err)?;
    Ok(Some(before))
}

/// Move item `id` into `basket`, dropping its hold; what it was, `None`
/// when there is no such item.
pub fn move_tx(
    conn: &Connection,
    id: i64,
    basket: Basket,
) -> Result<Option<ContextItem>, DomainError> {
    let Some(before) = get_tx(conn, id)? else {
        return Ok(None);
    };
    if before.basket() == basket {
        // Where it is already: still a move, which drops the hold.
        conn.execute(
            "UPDATE context_item SET held_at = NULL WHERE id = ?1",
            params![id],
        )
        .map_err(map_sql_err)?;
        return Ok(Some(before));
    }
    let (thread_id, basket_id) = basket.columns();
    // The hold is about the thread's own basket: a move drops it.
    conn.execute(
        "UPDATE context_item SET thread_id = ?2, basket_id = ?3, held_at = NULL WHERE id = ?1",
        params![id, thread_id, basket_id],
    )
    .map_err(map_sql_err)?;
    Ok(Some(before))
}

/// `basket`'s items, oldest first.
pub fn items_tx(conn: &Connection, basket: Basket) -> Result<Vec<ContextItem>, DomainError> {
    let (sql, id) = match basket {
        Basket::Thread(t) => (
            "SELECT * FROM context_item WHERE thread_id = ?1 ORDER BY added_at, id",
            t.value(),
        ),
        Basket::Named(b) => (
            "SELECT * FROM context_item WHERE basket_id = ?1 ORDER BY added_at, id",
            b,
        ),
    };
    conn.prepare(sql)
        .and_then(|mut stmt| {
            stmt.query_map(params![id], row_to_item)?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .map_err(map_sql_err)
}

/// Empty `basket`; what it held.
pub fn clear_tx(conn: &Connection, basket: Basket) -> Result<Vec<ContextItem>, DomainError> {
    let before = items_tx(conn, basket)?;
    for item in &before {
        conn.execute("DELETE FROM context_item WHERE id = ?1", params![item.id])
            .map_err(map_sql_err)?;
    }
    Ok(before)
}

/// A basket's name as kept: trimmed, 1 to [`NAME_MAX`] characters, not
/// the thread's own basket's, and not starting with `@` (the app's marks
/// for This Thread and a new basket share the names' space).
pub fn basket_name(raw: &str) -> Result<String, DomainError> {
    let name = raw.trim();
    if name.is_empty() {
        return Err(DomainError::Invalid("a basket needs a name".into()));
    }
    if name.chars().count() > NAME_MAX {
        return Err(DomainError::Invalid(format!(
            "a basket's name is at most {NAME_MAX} characters"
        )));
    }
    if name.starts_with('@') {
        return Err(DomainError::Invalid(
            "a basket's name may not start with \"@\"".into(),
        ));
    }
    if name.eq_ignore_ascii_case(THREAD_BASKET) {
        return Err(DomainError::Invalid(format!(
            "\"{THREAD_BASKET}\" is the thread's own basket: name it something else"
        )));
    }
    Ok(name.to_string())
}

/// The named basket called `name` (any case), if there is one.
pub fn basket_by_name_tx(
    conn: &Connection,
    name: &str,
) -> Result<Option<NamedBasket>, DomainError> {
    conn.query_row(
        "SELECT * FROM context_basket WHERE name = ?1",
        params![name.trim()],
        row_to_basket,
    )
    .optional()
    .map_err(map_sql_err)
}

/// The named basket `id`, if it exists.
pub fn get_basket_tx(conn: &Connection, id: i64) -> Result<Option<NamedBasket>, DomainError> {
    conn.query_row(
        "SELECT * FROM context_basket WHERE id = ?1",
        params![id],
        row_to_basket,
    )
    .optional()
    .map_err(map_sql_err)
}

/// Every named basket, by name.
pub fn baskets_tx(conn: &Connection) -> Result<Vec<NamedBasket>, DomainError> {
    conn.prepare("SELECT * FROM context_basket ORDER BY name")
        .and_then(|mut stmt| {
            stmt.query_map([], row_to_basket)?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .map_err(map_sql_err)
}

/// Make a named basket; refused when the name is taken or not a name.
pub fn create_basket_tx(conn: &Connection, name: &str) -> Result<NamedBasket, DomainError> {
    let name = basket_name(name)?;
    if basket_by_name_tx(conn, &name)?.is_some() {
        return Err(DomainError::Invalid(format!(
            "there is a basket named \"{name}\" already"
        )));
    }
    conn.execute(
        "INSERT INTO context_basket (name, created_at) VALUES (?1, ?2)",
        params![name, ts_to_string(Timestamp::now())],
    )
    .map_err(map_sql_err)?;
    let id = conn.last_insert_rowid();
    Ok(get_basket_tx(conn, id)?.expect("the basket just made"))
}

/// The named basket called `name`, made when there is none; and whether it
/// was made.
pub fn ensure_basket_tx(conn: &Connection, name: &str) -> Result<(NamedBasket, bool), DomainError> {
    let name = basket_name(name)?;
    match basket_by_name_tx(conn, &name)? {
        Some(b) => Ok((b, false)),
        None => Ok((create_basket_tx(conn, &name)?, true)),
    }
}

/// Rename basket `id`; what it was. Refused when the name is another
/// basket's or not a name.
pub fn rename_basket_tx(
    conn: &Connection,
    id: i64,
    name: &str,
) -> Result<Option<NamedBasket>, DomainError> {
    let name = basket_name(name)?;
    let Some(before) = get_basket_tx(conn, id)? else {
        return Ok(None);
    };
    if basket_by_name_tx(conn, &name)?.is_some_and(|b| b.id != id) {
        return Err(DomainError::Invalid(format!(
            "there is a basket named \"{name}\" already"
        )));
    }
    conn.execute(
        "UPDATE context_basket SET name = ?2 WHERE id = ?1",
        params![id, name],
    )
    .map_err(map_sql_err)?;
    Ok(Some(before))
}

/// Delete basket `id` and its items; what they were.
pub fn delete_basket_tx(
    conn: &Connection,
    id: i64,
) -> Result<Option<(NamedBasket, Vec<ContextItem>)>, DomainError> {
    let Some(basket) = get_basket_tx(conn, id)? else {
        return Ok(None);
    };
    let items = items_tx(conn, Basket::Named(id))?;
    conn.execute("DELETE FROM context_item WHERE basket_id = ?1", params![id])
        .map_err(map_sql_err)?;
    conn.execute("DELETE FROM context_basket WHERE id = ?1", params![id])
        .map_err(map_sql_err)?;
    Ok(Some((basket, items)))
}

/// What [`set_next_tx`] changed, to put back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NextBefore {
    /// The named basket that was next for the thread (none: This Thread).
    pub basket: Option<i64>,
    /// The thread the newly chosen basket was next for before, when it was
    /// another one's.
    pub basket_was_next_for: Option<i64>,
}

/// The named basket set to go with `thread`'s next prompt, if any.
pub fn next_basket_tx(
    conn: &Connection,
    thread: ThreadId,
) -> Result<Option<NamedBasket>, DomainError> {
    conn.query_row(
        "SELECT * FROM context_basket WHERE next_thread_id = ?1",
        params![thread.value()],
        row_to_basket,
    )
    .optional()
    .map_err(map_sql_err)
}

/// Set what `thread`'s next prompt carries: the named basket `basket`, or
/// (`None`) the thread's own. A basket is next for one thread at a time: one
/// that was another thread's leaves it (that thread sends its own again).
pub fn set_next_tx(
    conn: &Connection,
    thread: ThreadId,
    basket: Option<i64>,
) -> Result<NextBefore, DomainError> {
    let was = next_basket_tx(conn, thread)?.map(|b| b.id);
    let moved_from = match basket {
        Some(id) => get_basket_tx(conn, id)?
            .ok_or_else(|| DomainError::Invalid(format!("no basket {id}")))?
            .next_thread_id
            .filter(|t| *t != thread.value()),
        None => None,
    };
    conn.execute(
        "UPDATE context_basket SET next_thread_id = NULL WHERE next_thread_id = ?1",
        params![thread.value()],
    )
    .map_err(map_sql_err)?;
    if let Some(id) = basket {
        conn.execute(
            "UPDATE context_basket SET next_thread_id = ?2 WHERE id = ?1",
            params![id, thread.value()],
        )
        .map_err(map_sql_err)?;
    }
    Ok(NextBefore {
        basket: was,
        basket_was_next_for: moved_from,
    })
}

/// What `thread`'s next prompt would carry, oldest first: the items of the
/// named basket set next for it, or — with none set, or that one empty — its
/// own that are not held (put back: [`put_back_tx`]). The rule is
/// `v_context_next`'s, the one statement of it.
pub fn waiting_for_thread_tx(
    conn: &Connection,
    thread: ThreadId,
) -> Result<Vec<WaitingItem>, DomainError> {
    conn.prepare(
        "SELECT c.*, b.name AS basket_name,
                s.id AS s_id, s.title AS s_title, s.branch AS s_branch
           FROM context_item c
           LEFT JOIN context_basket b ON b.id = c.basket_id
           LEFT JOIN streams s ON s.id = c.stream_id
          WHERE c.id IN (SELECT item_id FROM v_context_next WHERE thread_id = ?1)
          ORDER BY c.added_at, c.id",
    )
    .and_then(|mut stmt| {
        stmt.query_map(params![thread.value()], |row| {
            let stream = match row.get::<_, Option<i64>>("s_id")? {
                Some(id) => Some(ItemStream {
                    id,
                    title: row.get("s_title")?,
                    branch: row.get("s_branch")?,
                }),
                None => None,
            };
            Ok(WaitingItem {
                item: row_to_item(row)?,
                basket: row.get("basket_name")?,
                stream,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()
    })
    .map_err(map_sql_err)
}

/// A prompt to `thread` carried `items`: link the turn they landed in —
/// the thread's open turn (of `session` when known), which the prompt
/// opened or went into — to what it was given (`prompt_mention`: each
/// item's page or source), keep a copy of them as the thread's last send
/// (its earlier one replaced; [`put_back_tx`]), then delete the items; a
/// named basket they came from stops being next, so the thread sends its own
/// again. With no turn open nothing is linked; the items still go.
pub fn take_delivered_tx(
    conn: &Connection,
    thread: ThreadId,
    session: Option<i64>,
    items: &[i64],
) -> Result<(), DomainError> {
    use oxplow_domain::uri::build::turn_uri;
    let turn: Option<i64> = conn
        .query_row(
            "SELECT id FROM agent_turn
              WHERE thread_id = ?1 AND ended_at IS NULL
                AND (?2 IS NULL OR agent_session_id = ?2)
              ORDER BY started_at DESC, id DESC LIMIT 1",
            params![thread.value(), session],
            |r| r.get(0),
        )
        .optional()
        .map_err(map_sql_err)?;
    let taken: Vec<ContextItem> = items
        .iter()
        .map(|id| get_tx(conn, *id))
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .flatten()
        .collect();
    if let Some(turn) = turn {
        let source = turn_uri(oxplow_domain::AgentTurnId::new(turn));
        let mention = |target: String| {
            crate::page_ref_store::upsert_edge_tx(
                conn,
                &crate::page_ref_store::PageRefEdge::new(
                    &source,
                    target,
                    crate::page_ref_projections::RT_PROMPT_MENTION,
                ),
            )
        };
        for item in &taken {
            if let Some(uri) = &item.source_uri {
                mention(uri.clone())?;
            }
        }
    }
    if !taken.is_empty() {
        conn.execute(
            "DELETE FROM context_sent_item WHERE thread_id = ?1",
            params![thread.value()],
        )
        .map_err(map_sql_err)?;
    }
    let sent_at = ts_to_string(Timestamp::now());
    for item in &taken {
        let basket_name = match item.basket_id {
            Some(id) => get_basket_tx(conn, id)?.map(|b| b.name),
            None => None,
        };
        conn.execute(
            "INSERT INTO context_sent_item
               (thread_id, basket_name, stream_id, kind, source_uri, label, text, around, note, added_at, sent_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                thread.value(),
                basket_name,
                item.stream_id,
                item.kind.as_str(),
                item.source_uri,
                item.label,
                item.text,
                item.around,
                item.note,
                item.added_at,
                sent_at
            ],
        )
        .map_err(map_sql_err)?;
        conn.execute("DELETE FROM context_item WHERE id = ?1", params![item.id])
            .map_err(map_sql_err)?;
        if let Some(basket) = item.basket_id {
            conn.execute(
                "UPDATE context_basket SET next_thread_id = NULL
                  WHERE id = ?1 AND next_thread_id = ?2",
                params![basket, thread.value()],
            )
            .map_err(map_sql_err)?;
        }
    }
    Ok(())
}

/// One item of a thread's last send, as it went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentItem {
    pub id: i64,
    /// The named basket it came from; none: the thread's own.
    pub basket_name: Option<String>,
    pub item: NewItem,
    /// When it was first added to a basket.
    pub added_at: String,
    pub sent_at: String,
}

/// `thread`'s last send, in the order it went; empty when there is none (or
/// it was put back).
pub fn sent_tx(conn: &Connection, thread: ThreadId) -> Result<Vec<SentItem>, DomainError> {
    conn.prepare("SELECT * FROM context_sent_item WHERE thread_id = ?1 ORDER BY id")
        .and_then(|mut stmt| {
            stmt.query_map(params![thread.value()], |row| {
                Ok(SentItem {
                    id: row.get("id")?,
                    basket_name: row.get("basket_name")?,
                    item: NewItem {
                        stream_id: row.get("stream_id")?,
                        source_uri: row.get("source_uri")?,
                        label: row.get("label")?,
                        text: row.get("text")?,
                        around: row.get("around")?,
                        note: row.get("note")?,
                    },
                    added_at: row.get("added_at")?,
                    sent_at: row.get("sent_at")?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()
        })
        .map_err(map_sql_err)
}

/// Put `thread`'s last send back: each item to the basket it came from (a
/// named basket by name, made again when it was deleted), with its note and
/// the time it was first added. It does not choose what goes next: an item
/// back in the thread's own basket is **held**, so the next prompt doesn't
/// carry it until Send Next on This Thread ([`release_held_tx`]); a named
/// basket goes only when it is chosen. The copy is gone after. The new
/// items' ids, in order; empty when there was nothing to put back.
pub fn put_back_tx(conn: &Connection, thread: ThreadId) -> Result<Vec<i64>, DomainError> {
    let sent = sent_tx(conn, thread)?;
    let mut ids = Vec::new();
    for s in &sent {
        let basket = match &s.basket_name {
            Some(name) => Basket::Named(ensure_basket_tx(conn, name)?.0.id),
            None => Basket::Thread(thread),
        };
        let id = insert_tx(conn, basket, &s.item, &s.added_at)?;
        if matches!(basket, Basket::Thread(_)) {
            hold_tx(conn, &[id])?;
        }
        ids.push(id);
    }
    conn.execute(
        "DELETE FROM context_sent_item WHERE thread_id = ?1",
        params![thread.value()],
    )
    .map_err(map_sql_err)?;
    Ok(ids)
}

/// Release `thread`'s held items (Send Next on This Thread), so its next
/// prompt carries them; their ids, oldest first.
pub fn release_held_tx(conn: &Connection, thread: ThreadId) -> Result<Vec<i64>, DomainError> {
    let held: Vec<i64> = items_tx(conn, Basket::Thread(thread))?
        .into_iter()
        .filter(|i| i.held_at.is_some())
        .map(|i| i.id)
        .collect();
    conn.execute(
        "UPDATE context_item SET held_at = NULL WHERE thread_id = ?1 AND held_at IS NOT NULL",
        params![thread.value()],
    )
    .map_err(map_sql_err)?;
    Ok(held)
}

/// [`hold_tx`] for the items of `thread`'s own basket only: an id in another
/// thread's basket (or a named one, or gone) is left alone.
pub fn hold_for_thread_tx(
    conn: &Connection,
    thread: ThreadId,
    ids: &[i64],
) -> Result<(), DomainError> {
    let now = ts_to_string(Timestamp::now());
    for id in ids {
        conn.execute(
            "UPDATE context_item SET held_at = ?3
              WHERE id = ?1 AND thread_id = ?2 AND held_at IS NULL",
            params![id, thread.value(), now],
        )
        .map_err(map_sql_err)?;
    }
    Ok(())
}

/// Hold the thread-basket items `ids` (what undoing a release does): the
/// next prompt doesn't carry them. An item in a named basket, or gone, is
/// left alone.
pub fn hold_tx(conn: &Connection, ids: &[i64]) -> Result<(), DomainError> {
    let now = ts_to_string(Timestamp::now());
    for id in ids {
        conn.execute(
            "UPDATE context_item SET held_at = ?2
              WHERE id = ?1 AND thread_id IS NOT NULL AND held_at IS NULL",
            params![id, now],
        )
        .map_err(map_sql_err)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Database;

    /// Two streams with a thread each: thread 1 in stream 1 (`main`), thread
    /// 2 in stream 2 (`feature`).
    async fn with_threads() -> (Database, ThreadId, ThreadId) {
        let db = Database::in_memory();
        db.transaction(|tx| {
            tx.execute_batch(
                "INSERT INTO streams (id, kind, title, branch, branch_ref, branch_source, worktree_path, created_at, updated_at)
                   VALUES (1, 'primary', 'p', 'main', 'refs/heads/main', 'local', '/tmp/x', '2026-01-01', '2026-01-01'),
                          (2, 'worktree', 'Feature', 'feature', 'refs/heads/feature', 'local', '/tmp/y', '2026-01-01', '2026-01-01');
                 INSERT INTO threads (id, stream_id, title, created_at, updated_at)
                   VALUES (1, 1, 'T', '2026-01-01', '2026-01-01'),
                          (2, 2, 'U', '2026-01-01', '2026-01-01');",
            )
            .map_err(map_sql_err)
        })
        .await
        .unwrap();
        (db, ThreadId::new(1), ThreadId::new(2))
    }

    fn page(uri: &str) -> NewItem {
        NewItem {
            source_uri: Some(uri.into()),
            ..NewItem::default()
        }
    }

    /// A page and a piece of text go in; the text wins the kind when an
    /// item has both (its `source_uri` is where it came from); nothing is refused.
    #[tokio::test]
    async fn items_are_pages_or_text_and_wait_in_order() {
        let (db, thread, _) = with_threads().await;
        let (p, t) = db
            .transaction(move |tx| {
                let p = add_tx(
                    tx,
                    Basket::Thread(thread),
                    &page("oxplow:oxplow/commit?sha=abc"),
                )?;
                let t = add_tx(
                    tx,
                    Basket::Thread(thread),
                    &NewItem {
                        source_uri: Some("oxplow:oxplow/file?path=a.rs#lines=1-2".into()),
                        text: Some("fn a() {}".into()),
                        ..NewItem::default()
                    },
                )?;
                Ok((p, t))
            })
            .await
            .unwrap();
        let waiting = db
            .read(move |c| items_tx(c, Basket::Thread(thread)))
            .await
            .unwrap();
        assert_eq!(
            waiting.iter().map(|i| (i.id, i.kind)).collect::<Vec<_>>(),
            [(p, ContextKind::Page), (t, ContextKind::Text)]
        );
        let empty = db
            .transaction(move |tx| add_tx(tx, Basket::Thread(thread), &NewItem::default()))
            .await;
        assert!(empty.is_err());
    }

    /// A note rides its item; it can be set, changed and cleared.
    #[tokio::test]
    async fn an_items_note_can_be_set_and_cleared() {
        let (db, thread, _) = with_threads().await;
        let id = db
            .transaction(move |tx| {
                add_tx(
                    tx,
                    Basket::Thread(thread),
                    &NewItem {
                        text: Some("fn a() {}".into()),
                        note: Some("handle the empty case".into()),
                        ..NewItem::default()
                    },
                )
            })
            .await
            .unwrap();
        let before = db
            .transaction(move |tx| set_note_tx(tx, id, Some("rename it")))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(before.note.as_deref(), Some("handle the empty case"));
        db.transaction(move |tx| set_note_tx(tx, id, None))
            .await
            .unwrap();
        let item = db.read(move |c| get_tx(c, id)).await.unwrap().unwrap();
        assert_eq!(item.note, None);
    }

    /// A basket's name is trimmed, short, not the thread basket's, and
    /// unique in any case.
    #[tokio::test]
    async fn a_baskets_name_is_checked() {
        let (db, _, _) = with_threads().await;
        let made = db
            .transaction(|tx| create_basket_tx(tx, "  Auth research "))
            .await
            .unwrap();
        assert_eq!(made.name, "Auth research");
        for bad in [
            "",
            "   ",
            "this thread",
            "@thread",
            " @new",
            "@Auth",
            &"x".repeat(NAME_MAX + 1),
            "AUTH RESEARCH",
        ] {
            let bad = bad.to_string();
            let refused = db.transaction(move |tx| create_basket_tx(tx, &bad)).await;
            assert!(refused.is_err());
        }
        let (again, created) = db
            .transaction(|tx| ensure_basket_tx(tx, "auth research"))
            .await
            .unwrap();
        assert_eq!((again.id, created), (made.id, false));
        let other = db
            .transaction(|tx| create_basket_tx(tx, "Release"))
            .await
            .unwrap();
        let taken = db
            .transaction(move |tx| rename_basket_tx(tx, other.id, "Auth Research"))
            .await;
        assert!(taken.is_err());
        let marked = db
            .transaction(move |tx| rename_basket_tx(tx, other.id, "@thread"))
            .await;
        assert!(marked.is_err(), "a name may not start with @");
        assert!(db
            .transaction(|tx| create_basket_tx(tx, "Mail @home"))
            .await
            .is_ok());
        let before = db
            .transaction(move |tx| rename_basket_tx(tx, other.id, "Release notes"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(before.name, "Release");
    }

    /// Clear, remove and move take only what they're asked for and say what
    /// it was; deleting a basket takes its items.
    #[tokio::test]
    async fn clear_remove_move_and_delete() {
        let (db, thread, _) = with_threads().await;
        let (basket, ids) = db
            .transaction(move |tx| {
                let basket = create_basket_tx(tx, "Auth")?.id;
                let mut ids = Vec::new();
                for n in 0..3 {
                    ids.push(add_tx(
                        tx,
                        Basket::Thread(thread),
                        &page(&format!("oxplow:oxplow/knowledge?id={n}&store=oxwiki")),
                    )?);
                }
                Ok((basket, ids))
            })
            .await
            .unwrap();
        let (first, second) = (ids[0], ids[1]);
        let removed = db
            .transaction(move |tx| remove_tx(tx, first))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            removed.source_uri.as_deref(),
            Some("oxplow:oxplow/knowledge?id=0&store=oxwiki")
        );
        let before = db
            .transaction(move |tx| move_tx(tx, second, Basket::Named(basket)))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(before.basket(), Basket::Thread(thread));
        let cleared = db
            .transaction(move |tx| clear_tx(tx, Basket::Thread(thread)))
            .await
            .unwrap();
        assert_eq!(cleared.len(), 1);
        let in_basket = db
            .read(move |c| items_tx(c, Basket::Named(basket)))
            .await
            .unwrap();
        assert_eq!(in_basket.iter().map(|i| i.id).collect::<Vec<_>>(), [second]);
        let (gone, items) = db
            .transaction(move |tx| delete_basket_tx(tx, basket))
            .await
            .unwrap()
            .unwrap();
        assert_eq!((gone.name.as_str(), items.len()), ("Auth", 1));
        assert!(db.read(move |c| get_tx(c, second)).await.unwrap().is_none());
    }

    /// A thread's next prompt carries one basket: its own, or the named
    /// basket set next for it, with the stream each item was collected in. A
    /// basket is next for one thread at a time; an empty one set next sends
    /// the thread's own instead.
    #[tokio::test]
    async fn a_thread_sends_its_own_basket_or_the_one_set_next() {
        let (db, thread, other) = with_threads().await;
        let (own, auth, auth_item, empty) = db
            .transaction(move |tx| {
                let auth = create_basket_tx(tx, "Auth")?.id;
                let empty = create_basket_tx(tx, "Empty")?.id;
                let auth_item = add_tx(
                    tx,
                    Basket::Named(auth),
                    &NewItem {
                        stream_id: Some(2),
                        ..page("oxplow:oxplow/file?path=z.rs")
                    },
                )?;
                let own = add_tx(
                    tx,
                    Basket::Thread(thread),
                    &page("oxplow:oxplow/commit?sha=o"),
                )?;
                Ok((own, auth, auth_item, empty))
            })
            .await
            .unwrap();
        let sends = |db: &Database| {
            let db = db.clone();
            async move {
                db.read(move |c| waiting_for_thread_tx(c, thread))
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|w| (w.item.id, w.basket))
                    .collect::<Vec<_>>()
            }
        };
        assert_eq!(sends(&db).await, [(own, None)]);

        let before = db
            .transaction(move |tx| set_next_tx(tx, thread, Some(auth)))
            .await
            .unwrap();
        assert_eq!(
            before,
            NextBefore {
                basket: None,
                basket_was_next_for: None
            }
        );
        let waiting = db
            .read(move |c| waiting_for_thread_tx(c, thread))
            .await
            .unwrap();
        assert_eq!(
            waiting
                .iter()
                .map(|w| (w.item.id, w.basket.clone()))
                .collect::<Vec<_>>(),
            [(auth_item, Some("Auth".to_string()))]
        );
        assert_eq!(
            waiting[0].stream,
            Some(ItemStream {
                id: 2,
                title: "Feature".into(),
                branch: "feature".into()
            })
        );

        // Set next for the other thread, it leaves this one.
        let moved = db
            .transaction(move |tx| set_next_tx(tx, other, Some(auth)))
            .await
            .unwrap();
        assert_eq!(
            moved,
            NextBefore {
                basket: None,
                basket_was_next_for: Some(thread.value())
            }
        );
        assert_eq!(sends(&db).await, [(own, None)]);

        // An empty basket set next: the thread's own goes.
        let back = db
            .transaction(move |tx| set_next_tx(tx, thread, Some(empty)))
            .await
            .unwrap();
        assert_eq!(back.basket, None);
        assert_eq!(sends(&db).await, [(own, None)]);
        let cleared = db
            .transaction(move |tx| set_next_tx(tx, thread, None))
            .await
            .unwrap();
        assert_eq!(cleared.basket, Some(empty));
        assert!(db
            .read(move |c| next_basket_tx(c, thread))
            .await
            .unwrap()
            .is_none());
    }

    /// Delivery links the turn to what it was given, deletes the items and sends the thread's own again; an item
    /// added after the build stays, and with no turn open the items still go.
    #[tokio::test]
    async fn delivery_links_the_turn_deletes_the_items_and_resets_what_goes_next() {
        let (db, thread, _) = with_threads().await;
        let (basket, own, sent, later) = db
            .transaction(move |tx| {
                let basket = create_basket_tx(tx, "Auth")?.id;
                let own = add_tx(tx, Basket::Thread(thread), &page("oxplow:oxplow/commit?sha=abc1234"))?;
                let sent = add_tx(tx, Basket::Named(basket), &page("oxplow:oxplow/commit?sha=def5678"))?;
                set_next_tx(tx, thread, Some(basket))?;
                tx.execute(
                    "INSERT INTO agent_turn (id, thread_id, prompt, started_at) VALUES (3, 1, 'p', 'a')",
                    [],
                )
                .map_err(map_sql_err)?;
                // Added after the prompt was built: not in what it carried.
                let later = add_tx(tx, Basket::Thread(thread), &page("oxplow:oxplow/commit?sha=later"))?;
                take_delivered_tx(tx, thread, None, &[own, sent])?;
                Ok((basket, own, sent, later))
            })
            .await
            .unwrap();
        let (edges, next_for): (Vec<String>, Option<i64>) = db
            .read(move |c| {
                let mut stmt = c
                    .prepare("SELECT target_uri FROM page_ref WHERE source_uri = 'oxplow:oxplow/turn?id=trn3' ORDER BY target_uri")
                    .map_err(map_sql_err)?;
                let edges = stmt
                    .query_map([], |r| r.get(0))
                    .map_err(map_sql_err)?
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(map_sql_err)?;
                Ok((edges, get_basket_tx(c, basket)?.unwrap().next_thread_id))
            })
            .await
            .unwrap();
        assert_eq!(
            edges,
            [
                "oxplow:oxplow/commit?sha=abc1234".to_string(),
                "oxplow:oxplow/commit?sha=def5678".to_string(),
            ]
        );
        assert_eq!(next_for, None, "Send Next lasts one send");
        for gone in [own, sent] {
            assert!(db.read(move |c| get_tx(c, gone)).await.unwrap().is_none());
        }
        assert!(db.read(move |c| get_tx(c, later)).await.unwrap().is_some());

        // No turn open: nothing linked, the item still goes.
        let next = db
            .transaction(move |tx| {
                tx.execute("UPDATE agent_turn SET ended_at = 'b'", [])
                    .map_err(map_sql_err)?;
                take_delivered_tx(tx, thread, None, &[later])?;
                Ok(later)
            })
            .await
            .unwrap();
        assert!(db.read(move |c| get_tx(c, next)).await.unwrap().is_none());
    }

    /// A send keeps a copy as the thread's last send, the next send replacing
    /// it; Put Back returns the items, notes kept, to the basket they came
    /// from — made again when it was deleted — without choosing it to go
    /// next.
    #[tokio::test]
    async fn the_last_send_is_put_back_where_it_came_from() {
        let (db, thread, _) = with_threads().await;
        let (basket, first) = db
            .transaction(move |tx| {
                let basket = create_basket_tx(tx, "Auth")?.id;
                let first = add_tx(
                    tx,
                    Basket::Named(basket),
                    &NewItem {
                        note: Some("look".into()),
                        stream_id: Some(2),
                        ..page("oxplow:oxplow/commit?sha=a")
                    },
                )?;
                set_next_tx(tx, thread, Some(basket))?;
                take_delivered_tx(tx, thread, None, &[first])?;
                Ok((basket, first))
            })
            .await
            .unwrap();
        let sent = db.read(move |c| sent_tx(c, thread)).await.unwrap();
        assert_eq!(
            sent.iter()
                .map(|s| (s.basket_name.clone(), s.item.note.clone()))
                .collect::<Vec<_>>(),
            [(Some("Auth".to_string()), Some("look".to_string()))]
        );
        assert!(db.read(move |c| get_tx(c, first)).await.unwrap().is_none());

        // Deleted since: Put Back makes it again, sent next.
        let back = db
            .transaction(move |tx| {
                delete_basket_tx(tx, basket)?;
                put_back_tx(tx, thread)
            })
            .await
            .unwrap();
        assert_eq!(back.len(), 1);
        let (restored, next) = db
            .read(move |c| {
                let b = basket_by_name_tx(c, "Auth")?.unwrap();
                Ok((
                    items_tx(c, Basket::Named(b.id))?,
                    next_basket_tx(c, thread)?.map(|n| n.name),
                ))
            })
            .await
            .unwrap();
        assert_eq!(
            restored
                .iter()
                .map(|i| (i.source_uri.clone(), i.note.clone(), i.stream_id))
                .collect::<Vec<_>>(),
            [(
                Some("oxplow:oxplow/commit?sha=a".to_string()),
                Some("look".to_string()),
                Some(2)
            )]
        );
        assert_eq!(next, None, "putting back doesn't send it next");
        assert!(db
            .read(move |c| sent_tx(c, thread))
            .await
            .unwrap()
            .is_empty());

        // The next send replaces the copy.
        db.transaction(move |tx| {
            let own = add_tx(
                tx,
                Basket::Thread(thread),
                &page("oxplow:oxplow/commit?sha=b"),
            )?;
            let mine = add_tx(
                tx,
                Basket::Thread(thread),
                &page("oxplow:oxplow/commit?sha=c"),
            )?;
            take_delivered_tx(tx, thread, None, &[own])?;
            take_delivered_tx(tx, thread, None, &[mine])
        })
        .await
        .unwrap();
        let sent = db.read(move |c| sent_tx(c, thread)).await.unwrap();
        assert_eq!(
            sent.iter()
                .map(|s| (s.basket_name.clone(), s.item.source_uri.clone()))
                .collect::<Vec<_>>(),
            [(None, Some("oxplow:oxplow/commit?sha=c".to_string()))]
        );
    }

    /// Put Back into the thread's own basket holds the items: the next
    /// prompt carries nothing, an add doesn't release them (only the new
    /// item goes), and Send Next on This Thread (`release_held_tx`) does.
    /// The items keep the time they were first added.
    #[tokio::test]
    async fn put_back_into_the_threads_own_basket_holds_until_send_next() {
        let (db, thread, _) = with_threads().await;
        let first = db
            .transaction(move |tx| {
                let first = add_tx(
                    tx,
                    Basket::Thread(thread),
                    &page("oxplow:oxplow/commit?sha=a"),
                )?;
                tx.execute(
                    "UPDATE context_item SET added_at = '2026-01-02T00:00:00Z' WHERE id = ?1",
                    params![first],
                )
                .map_err(map_sql_err)?;
                take_delivered_tx(tx, thread, None, &[first])?;
                Ok(first)
            })
            .await
            .unwrap();
        let back = db
            .transaction(move |tx| put_back_tx(tx, thread))
            .await
            .unwrap();
        assert_eq!(back.len(), 1);
        let item = db
            .read({
                let id = back[0];
                move |c| get_tx(c, id)
            })
            .await
            .unwrap()
            .unwrap();
        assert_ne!(item.id, first);
        assert!(item.held_at.is_some(), "put back is held: {item:?}");
        assert_eq!(
            item.added_at, "2026-01-02T00:00:00Z",
            "keeps when it was added"
        );
        let sends = |db: &Database| {
            let db = db.clone();
            async move {
                db.read(move |c| waiting_for_thread_tx(c, thread))
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|w| w.item.id)
                    .collect::<Vec<_>>()
            }
        };
        assert!(
            sends(&db).await.is_empty(),
            "held: the next prompt carries nothing"
        );

        // A new item goes alone; the held one stays held.
        let fresh = db
            .transaction(move |tx| {
                add_tx(
                    tx,
                    Basket::Thread(thread),
                    &page("oxplow:oxplow/commit?sha=b"),
                )
            })
            .await
            .unwrap();
        assert_eq!(sends(&db).await, [fresh]);

        // Send Next on This Thread releases it.
        let released = db
            .transaction(move |tx| release_held_tx(tx, thread))
            .await
            .unwrap();
        assert_eq!(released, [back[0]]);
        assert_eq!(sends(&db).await, [back[0], fresh]);

        // Holding again (what undoing the release does).
        db.transaction(move |tx| hold_tx(tx, &released))
            .await
            .unwrap();
        assert_eq!(sends(&db).await, [fresh]);
    }

    /// Holding by id is about the thread's own basket: another thread's item,
    /// or one in a named basket, is left alone.
    #[tokio::test]
    async fn hold_for_thread_leaves_other_baskets_items_alone() {
        let (db, thread, other) = with_threads().await;
        let (mine, theirs, named) = db
            .transaction(move |tx| {
                let basket = create_basket_tx(tx, "Auth")?.id;
                let mine = add_tx(
                    tx,
                    Basket::Thread(thread),
                    &page("oxplow:oxplow/commit?sha=a"),
                )?;
                let theirs = add_tx(
                    tx,
                    Basket::Thread(other),
                    &page("oxplow:oxplow/commit?sha=b"),
                )?;
                let named = add_tx(
                    tx,
                    Basket::Named(basket),
                    &page("oxplow:oxplow/commit?sha=c"),
                )?;
                hold_for_thread_tx(tx, thread, &[mine, theirs, named])?;
                Ok((mine, theirs, named))
            })
            .await
            .unwrap();
        let held = |id| {
            let db = db.clone();
            async move {
                db.read(move |c| get_tx(c, id))
                    .await
                    .unwrap()
                    .unwrap()
                    .held_at
                    .is_some()
            }
        };
        assert!(held(mine).await);
        assert!(
            !held(theirs).await,
            "another thread's item isn't held by this one"
        );
        assert!(!held(named).await, "a named basket's item isn't held");
    }

    /// A move to another basket drops the hold: it is only about the
    /// thread's own basket.
    #[tokio::test]
    async fn a_move_drops_the_hold() {
        let (db, thread, _) = with_threads().await;
        let (id, before) = db
            .transaction(move |tx| {
                let basket = create_basket_tx(tx, "Auth")?.id;
                let id = add_tx(
                    tx,
                    Basket::Thread(thread),
                    &page("oxplow:oxplow/commit?sha=a"),
                )?;
                hold_tx(tx, &[id])?;
                let before = move_tx(tx, id, Basket::Named(basket))?.unwrap();
                Ok((id, before))
            })
            .await
            .unwrap();
        assert!(before.held_at.is_some());
        let now = db.read(move |c| get_tx(c, id)).await.unwrap().unwrap();
        assert_eq!(now.held_at, None);
    }

    /// A thread's own items go with it; a basket set next for it stays, set for none.
    #[tokio::test]
    async fn deleting_a_thread_takes_its_items_and_frees_its_next_basket() {
        let (db, thread, _) = with_threads().await;
        let (basket, own) = db
            .transaction(move |tx| {
                let basket = create_basket_tx(tx, "Auth")?.id;
                add_tx(
                    tx,
                    Basket::Named(basket),
                    &page("oxplow:oxplow/commit?sha=a"),
                )?;
                let own = add_tx(
                    tx,
                    Basket::Thread(thread),
                    &page("oxplow:oxplow/commit?sha=b"),
                )?;
                set_next_tx(tx, thread, Some(basket))?;
                tx.execute("DELETE FROM threads WHERE id = 1", [])
                    .map_err(map_sql_err)?;
                Ok((basket, own))
            })
            .await
            .unwrap();
        assert!(db.read(move |c| get_tx(c, own)).await.unwrap().is_none());
        let kept = db
            .read(move |c| get_basket_tx(c, basket))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(kept.next_thread_id, None);
        assert_eq!(
            db.read(move |c| items_tx(c, Basket::Named(basket)))
                .await
                .unwrap()
                .len(),
            1
        );
    }
}
