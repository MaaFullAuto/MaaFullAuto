use planner_core::state::{Operation, Request, Status, Store};
use rusqlite::Connection;
use serde_json::json;

fn admit(store: &mut Store, id: &str) -> Operation {
    store
        .admit(
            id,
            Request {
                action: "fixture".into(),
                profile: None,
                idempotency_key: format!("key-{id}"),
                config_revision: "revision".into(),
                params: json!({}),
                latest_start_at: None,
            },
            0,
        )
        .unwrap()
}

#[test]
fn wal_commit_is_visible_to_reopened_store_while_an_older_reader_keeps_the_wal_alive() {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(root.path()).unwrap();
    let path = root.path().join("state.db");
    let mut reader = Connection::open(path).unwrap();
    let mode: String = reader
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
    let snapshot = reader.transaction().unwrap();
    let count = || {
        snapshot
            .query_row("SELECT count(*) FROM facts", [], |row| row.get::<_, u64>(0))
            .unwrap()
    };
    assert_eq!(count(), 0);
    store
        .put_fact("fixture", "versioned", None, json!(1))
        .unwrap();
    store
        .put_fact("fixture", "versioned", Some(1), json!(2))
        .unwrap();
    let operation = admit(&mut store, "terminal");
    store
        .finish(
            "terminal",
            Status::Succeeded,
            Some(json!({"result":true})),
            None,
        )
        .unwrap();
    assert_eq!(count(), 0);
    assert!(root.path().join("state.db-wal").metadata().unwrap().len() > 0);
    assert!(Store::open(root.path()).is_err());
    drop(store);
    let store = Store::open(root.path()).unwrap();
    assert_eq!(count(), 0);
    let fact = store.fact("fixture", "versioned").unwrap().unwrap();
    assert_eq!((fact.version, fact.value), (2, json!(2)));
    let finished = store
        .find(&operation.request.idempotency_key)
        .unwrap()
        .unwrap();
    assert_eq!(finished.status, Status::Succeeded);
    assert_eq!(finished.result, Some(json!({"result":true})));
    assert!(store.current().unwrap().is_empty());
}

#[test]
fn pages_include_live_and_archived_operations_in_id_order_after_restart() {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(root.path()).unwrap();
    for id in ["f", "a", "e", "b", "d", "c"] {
        let operation = admit(&mut store, id);
        if ["a", "c", "e"].contains(&id) {
            let archived = store
                .finish(id, Status::Succeeded, Some(json!({"id":id})), None)
                .unwrap();
            assert_eq!(
                store.admit("retry", operation.request.clone(), 0).unwrap(),
                archived
            );
        }
    }
    drop(store);
    let store = Store::open(root.path()).unwrap();
    let mut ids = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let page = store.list(cursor.as_deref(), 2).unwrap();
        if page.is_empty() {
            break;
        }
        cursor = page.last().map(|op| op.id.clone());
        ids.extend(page.into_iter().map(|op| op.id));
    }
    assert_eq!(ids, ["a", "b", "c", "d", "e", "f"]);
    assert!(store.list(None, 0).is_err());
    assert!(store.list(None, 1001).is_err());
}

#[test]
fn failed_terminal_event_rolls_back_the_status_binding_clock_and_sequence() {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(root.path()).unwrap();
    let inspector = Connection::open(root.path().join("state.db")).unwrap();
    let mut request = admit(&mut store, "source").request;
    request.action = "execution.run".into();
    request.idempotency_key = "execution".into();
    store
        .reserve_execution(
            "execution",
            request,
            1,
            json!({"dependencies":[{"id":"dep"}]}),
        )
        .unwrap();
    inspector
        .execute_batch(
            "CREATE TRIGGER reject_events BEFORE INSERT ON events
         BEGIN SELECT RAISE(ABORT, 'injected event failure'); END;",
        )
        .unwrap();
    assert!(
        store
            .finish_at("execution", Status::Succeeded, None, None, 2)
            .is_err()
    );
    let active = store.get("execution").unwrap().unwrap();
    assert_eq!(active.status, Status::Preparing);
    assert!(store.operation_view(&active).unwrap()["finished_at"].is_null());
    assert!(store.fact("execution", "execution").unwrap().is_some());
    assert!(store.facts("history.dependency").unwrap().is_empty());
    assert_eq!(store.events(0, 10).unwrap().len(), 1);
    inspector
        .execute_batch("DROP TRIGGER reject_events")
        .unwrap();
    let archived = store
        .finish_at("execution", Status::Succeeded, None, None, 2)
        .unwrap();
    assert_eq!(store.operation_view(&archived).unwrap()["finished_at"], 2);
    assert!(store.is_archived("execution").unwrap());
    assert!(store.fact("execution", "execution").unwrap().is_none());
    assert_eq!(store.facts("history.dependency").unwrap().len(), 1);
    assert_eq!(store.events(0, 10).unwrap()[1].sequence, 2);
}
