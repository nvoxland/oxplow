//! One authorizer per connection, and the policy a scope gives it.
//!
//! rusqlite takes `&mut Connection` to set an authorizer (from 0.41), which
//! code inside a transaction can't give: a `Transaction` lends only
//! `&Connection`. So every connection the pools open gets one authorizer as
//! it opens ([`install`], where the pool hands `&mut`), and a scope that
//! wants its statements authorized sets that connection's policy for as long
//! as it lasts ([`Policy::set`]): a read session (`semantic_layer::ReadSession`),
//! an extension's own SQL (`extension_store`).
//!
//! The authorizer runs on the thread that prepares the statement, so a policy
//! is kept per thread, and per connection: each connection knows its own id
//! (`oxplow_connection_id()`), and its authorizer applies only a policy set
//! for that id — another connection prepared on the same thread meanwhile is
//! never governed by it. With no policy set, it allows everything.

use std::cell::RefCell;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicI64, Ordering};

use rusqlite::functions::FunctionFlags;
use rusqlite::hooks::{AuthContext, Authorization};
use rusqlite::Connection;

/// A policy: what to say of each action a statement being prepared takes.
type Rule = Box<dyn FnMut(AuthContext<'_>) -> Authorization>;

thread_local! {
    /// The policies set on this thread, each with its connection's id, the
    /// latest last.
    static POLICIES: RefCell<Vec<(i64, Rule)>> = const { RefCell::new(Vec::new()) };
}

/// The next connection's id.
static NEXT_ID: AtomicI64 = AtomicI64::new(1);

/// The SQL function a connection answers its own id by.
const ID_FUNCTION: &str = "oxplow_connection_id";

/// Give a connection its id and its one authorizer, unless it has them: a
/// pool's connection gets them as it opens; one opened by hand (migrating
/// a template) when its datasets compile.
pub(crate) fn install(conn: &mut Connection) -> rusqlite::Result<()> {
    if conn
        .query_row(&format!("SELECT {ID_FUNCTION}()"), [], |r| {
            r.get::<_, i64>(0)
        })
        .is_ok()
    {
        return Ok(());
    }
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    conn.create_scalar_function(
        ID_FUNCTION,
        0,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        move |_| Ok(id),
    )?;
    conn.authorizer(Some(move |ctx: AuthContext<'_>| decide(id, ctx)))
}

/// What the policy set for connection `id` on this thread says of `ctx`;
/// allowed with none. A rule never prepares a statement itself: if one
/// did, the nested prepare would be allowed rather than deadlock.
fn decide(id: i64, ctx: AuthContext<'_>) -> Authorization {
    POLICIES.with(|policies| {
        let Ok(mut policies) = policies.try_borrow_mut() else {
            return Authorization::Allow;
        };
        match policies.iter_mut().rev().find(|(of, _)| *of == id) {
            Some((_, rule)) => rule(ctx),
            None => Authorization::Allow,
        }
    })
}

/// A policy in force on one connection, on this thread, until it drops.
pub(crate) struct Policy {
    id: i64,
    /// Kept on the thread it was set on.
    _here: PhantomData<*const ()>,
}

impl Policy {
    /// Authorize what `conn` prepares by `rule` from now until the returned
    /// guard drops. `conn` must be one the pools opened ([`install`]).
    pub(crate) fn set(
        conn: &Connection,
        rule: impl FnMut(AuthContext<'_>) -> Authorization + 'static,
    ) -> rusqlite::Result<Self> {
        let id: i64 = conn
            .prepare_cached(&format!("SELECT {ID_FUNCTION}()"))?
            .query_row([], |r| r.get(0))?;
        POLICIES.with(|policies| policies.borrow_mut().push((id, Box::new(rule))));
        Ok(Self {
            id,
            _here: PhantomData,
        })
    }
}

impl Drop for Policy {
    fn drop(&mut self) {
        POLICIES.with(|policies| {
            let mut policies = policies.borrow_mut();
            if let Some(at) = policies.iter().rposition(|(of, _)| *of == self.id) {
                drop(policies.remove(at));
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::hooks::AuthAction;

    fn opened() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        install(&mut conn).unwrap();
        conn.execute_batch("CREATE TABLE t (x)").unwrap();
        conn
    }

    fn deny_reads() -> impl FnMut(AuthContext<'_>) -> Authorization {
        |ctx| match ctx.action {
            AuthAction::Read { .. } => Authorization::Deny,
            _ => Authorization::Allow,
        }
    }

    #[test]
    fn a_policy_governs_its_connection_while_it_is_set() {
        let conn = opened();
        {
            let _policy = Policy::set(&conn, deny_reads()).unwrap();
            assert!(conn.prepare("SELECT x FROM t").is_err());
        }
        assert!(
            conn.prepare("SELECT x FROM t").is_ok(),
            "gone with its guard"
        );
    }

    #[test]
    fn a_policy_never_governs_another_connection_on_the_thread() {
        let governed = opened();
        let other = opened();
        let _policy = Policy::set(&governed, deny_reads()).unwrap();
        assert!(other.prepare("SELECT x FROM t").is_ok());
    }

    #[test]
    fn a_policy_works_inside_a_transaction() {
        let mut conn = opened();
        let tx = conn.transaction().unwrap();
        let _policy = Policy::set(&tx, deny_reads()).unwrap();
        assert!(tx.prepare("SELECT x FROM t").is_err());
    }
}
