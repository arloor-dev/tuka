//! WAL readers never borrow the writer. Checkout spans one consistent snapshot,
//! including multi-query reads (e.g. journal tip + bodies + imported prefix).
use super::{Connection, Error, Key, Result, Store, database, db};
use std::{
    ops::Deref,
    path::Path,
    sync::{Condvar, Mutex, MutexGuard},
};

pub(super) struct Readers {
    idle: Mutex<Vec<Connection>>,
    ready: Condvar,
}

impl Readers {
    pub(super) fn open(writer: &Connection, key: Option<&Key>) -> Result<Self> {
        let path = Path::new(writer.path().ok_or(Error::Storage)?);
        // Open while credentials are available; do not retain another copy of
        // the key. Live readers must follow the WAL, unlike immutable exports.
        let idle = (0..4)
            .map(|_| db::connect_mode(path, key, true, false))
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            idle: Mutex::new(idle),
            ready: Condvar::new(),
        })
    }
}

pub(super) enum Snapshot<'a> {
    Offline(MutexGuard<'a, Connection>),
    Live(&'a Readers, Option<Connection>),
}
impl Deref for Snapshot<'_> {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        match self {
            Self::Offline(conn) => conn,
            Self::Live(_, conn) => conn.as_ref().expect("checked out"),
        }
    }
}
impl Drop for Snapshot<'_> {
    fn drop(&mut self) {
        if let Self::Live(pool, slot) = self {
            let conn = slot.take().expect("checked out");
            if !conn.is_autocommit() {
                let _ = conn.execute_batch("ROLLBACK");
            }
            let mut idle = pool.idle.lock().unwrap_or_else(|e| e.into_inner());
            idle.push(conn);
            pool.ready.notify_one();
        }
    }
}
impl Store {
    pub(super) fn reader(&self) -> Result<Snapshot<'_>> {
        let Some(pool) = &self.readers else {
            return Ok(Snapshot::Offline(
                self.conn.lock().map_err(|_| Error::Storage)?,
            ));
        };
        let idle = pool.idle.lock().map_err(|_| Error::Storage)?;
        let mut idle = pool
            .ready
            .wait_while(idle, |v| v.is_empty())
            .map_err(|_| Error::Storage)?;
        let conn = idle.pop().ok_or(Error::Storage)?;
        drop(idle);
        let snapshot = Snapshot::Live(pool, Some(conn));
        snapshot.execute_batch("BEGIN DEFERRED").map_err(database)?;
        Ok(snapshot)
    }
}

#[test]
fn live_wal_readers_are_independent_read_only_snapshots() {
    for key in [None, Some(Key::new([23; 32]))] {
        let root = tempfile::tempdir().unwrap();
        let store = Store::open(root.path().join("state"), key.as_ref()).unwrap();
        let count = |db: &Connection| {
            db.query_row("SELECT count(*) FROM scopes", [], |r| r.get::<_, usize>(0))
                .unwrap()
        };
        let mut writer = store.conn.lock().unwrap();
        let tx = writer.transaction().unwrap();
        tx.execute(
            "INSERT INTO scopes(app,user,session,agent) VALUES('app','user','session','agent')",
            [],
        )
        .unwrap();
        assert_eq!(count(&tx), 1);
        let first = store.reader().unwrap();
        let second = store.reader().unwrap();
        assert_eq!((count(&first), count(&second)), (0, 0));
        tx.commit().unwrap();
        assert_eq!((count(&first), count(&second)), (0, 0));
        let fresh = store.reader().unwrap();
        assert_eq!(count(&fresh), 1);
        assert!(fresh.execute("DELETE FROM scopes", []).is_err());
        assert_eq!(store.scopes("app", "user", "agent").unwrap().len(), 1);
        drop((first, second, fresh));
        let idle = store.readers.as_ref().unwrap().idle.lock().unwrap();
        assert_eq!(idle.len(), 4);
        assert!(idle.iter().all(Connection::is_autocommit));
    }
}
