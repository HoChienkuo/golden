use golden_agent::{
    CheckpointMessage, Checkpointer, InMemoryCheckpointer, InMemoryStore, Message, Store, ToolCall,
};
use serde_json::json;

async fn write_turn(cp: &dyn Checkpointer) {
    let call = ToolCall {
        id: "c1".into(),
        name: "lookup".into(),
        arguments: r#"{"id":7}"#.into(),
    };
    // Tie timestamps across two appends to exercise the per-thread sequence.
    let record = |id, message| CheckpointMessage::new(id, "a", "run", 0, message, 100);
    cp.append(
        "a",
        vec![
            record("q", Message::user("find").name("alice")),
            record("call", Message::assistant("").tool_calls(vec![call])),
        ],
    )
    .await
    .unwrap();
    cp.append("a", vec![record("result", Message::tool("c1", "found"))])
        .await
        .unwrap();
    cp.append(
        "b",
        vec![CheckpointMessage::new(
            "other",
            "b",
            "run2",
            0,
            Message::user("private"),
            100,
        )],
    )
    .await
    .unwrap();
}

async fn check_turn(cp: &dyn Checkpointer) {
    let rows = cp.load("a").await.unwrap();
    assert_eq!(
        rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        ["q", "call", "result"]
    );
    assert!(rows.windows(2).all(|pair| pair[0].seq < pair[1].seq));
    assert_eq!(
        Message::from(rows[0].clone()).name.as_deref(),
        Some("alice")
    );
    let call = &rows[1].tool_calls[0];
    assert_eq!(call.id, "c1");
    assert_eq!(call.name, "lookup");
    assert_eq!(call.arguments, r#"{"id":7}"#);
    assert_eq!(rows[2].tool_call_id.as_deref(), Some("c1"));
    assert_eq!(rows[2].content, Message::tool("c1", "found").content);
    let ids = ["q".to_string()];
    cp.set_context("b", &ids, false).await.unwrap();
    assert_eq!(cp.load("a").await.unwrap(), rows);
    cp.set_context("a", &ids, false).await.unwrap();
    assert_eq!(cp.load("a").await.unwrap(), rows[1..]);
    cp.set_context("a", &ids, true).await.unwrap();
    assert_eq!(cp.load("a").await.unwrap(), rows);
    assert_eq!(cp.load("b").await.unwrap()[0].id, "other");
    assert!(cp.load("unknown").await.unwrap().is_empty());
}

#[tokio::test]
async fn checkpoint_preserves_tool_turns_and_scopes_visibility_to_one_thread() {
    let cp = InMemoryCheckpointer::new();
    write_turn(&cp).await;
    concurrent_appends(&cp).await;
    check_turn(&cp).await;
}

async fn write_items(store: &dyn Store) {
    store
        .put_batch(vec![
            (vec!["user".into(), "aa".into()], "key".into(), json!(1)),
            (vec!["user".into(), "b".into()], "key".into(), json!(2)),
            (vec!["users".into()], "key".into(), json!(3)),
        ])
        .await
        .unwrap();
    store
        .put(
            &vec!["user".into(), "aa".into()],
            "key",
            json!({"new":true}),
        )
        .await
        .unwrap();
}

async fn check_items(store: &dyn Store) {
    let prefix = vec!["user".into()];
    // The encoded "1:b" sorts before "2:aa", reversing the expected page order.
    let a = vec!["user".into(), "aa".into()];
    let b = vec!["user".into(), "b".into()];
    assert_eq!(
        store.get(&a, "key").await.unwrap().unwrap().value,
        json!({"new":true})
    );
    assert_eq!(
        store.list_namespaces(&prefix, 0, 10).await.unwrap(),
        [a.clone(), b.clone()]
    );
    assert_eq!(
        store.list_namespaces(&prefix, 1, 1).await.unwrap(),
        std::slice::from_ref(&b)
    );
    let all = store.search(&prefix, 0, 10).await.unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(store.search(&prefix, 1, 1).await.unwrap(), all[1..]);
    assert!(store.search(&prefix, 0, 0).await.unwrap().is_empty());
    store.delete(&a, "key").await.unwrap();
    assert!(store.get(&a, "key").await.unwrap().is_none());
    assert_eq!(store.get(&b, "key").await.unwrap().unwrap().value, json!(2));
    assert_eq!(store.search(&prefix, 0, 10).await.unwrap().len(), 1);
}

#[tokio::test]
async fn memory_store_isolates_keys_and_paginates_by_namespace_segment() {
    let store = InMemoryStore::new();
    write_items(&store).await;
    check_items(&store).await;
}

/// Writes two keys with different update times and asserts the most recently
/// updated one sorts first, regardless of key order.
async fn check_recent_write_first(store: &dyn Store) {
    let ns = vec!["recent".to_string()];
    // Write `a` first, then `z`. With equal timestamps `key ASC` would also put
    // `a` first, so `z` sorting first proves `updated_at` is doing the work.
    // Sleep a couple milliseconds so the writes cannot land on the same
    // millisecond.
    store.put(&ns, "a", json!(1)).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    store.put(&ns, "z", json!(2)).await.unwrap();
    let items = store.search(&ns, 0, 10).await.unwrap();
    assert_eq!(
        items
            .iter()
            .map(|item| item.key.as_str())
            .collect::<Vec<_>>(),
        ["z", "a"],
        "the last write must sort first"
    );
    let updated: Vec<i64> = items.iter().map(|item| item.updated_at).collect();
    assert!(
        updated[0] > updated[1],
        "updated_at must distinguish writes: {updated:?}"
    );
}

#[tokio::test]
async fn memory_store_orders_recent_writes_first() {
    check_recent_write_first(&InMemoryStore::new()).await;
}

#[cfg(feature = "persistence-sqlite")]
#[tokio::test]
async fn sqlite_orders_recent_writes_first() {
    let store = golden_agent::SqliteStore::connect("sqlite::memory:")
        .await
        .unwrap();
    store.migrate().await.unwrap();
    check_recent_write_first(&store).await;
}

#[cfg(feature = "persistence-sqlite")]
#[tokio::test]
async fn sqlite_reopens_tool_history_and_store_after_pool_shutdown() {
    use golden_agent::{SqliteCheckpointer, SqliteStore};
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePool};
    let dir = tempfile::tempdir().unwrap();
    let options = SqliteConnectOptions::new()
        .filename(dir.path().join("state.db"))
        .create_if_missing(true);
    let pool = SqlitePool::connect_with(options.clone()).await.unwrap();
    let cp = SqliteCheckpointer::new(pool.clone());
    let store = SqliteStore::new(pool.clone());
    cp.migrate().await.unwrap();
    store.migrate().await.unwrap();
    write_turn(&cp).await;
    concurrent_appends(&cp).await;
    write_items(&store).await;
    pool.close().await;

    let reopened = SqlitePool::connect_with(options).await.unwrap();
    check_turn(&SqliteCheckpointer::new(reopened.clone())).await;
    check_items(&SqliteStore::new(reopened.clone())).await;
    reopened.close().await;
}

#[cfg(feature = "persistence-sqlite")]
#[tokio::test]
async fn sqlite_matches_literal_segments_and_pages_in_segment_order() {
    let store = golden_agent::SqliteStore::connect("sqlite::memory:")
        .await
        .unwrap();
    store.migrate().await.unwrap();
    let prefix = vec!["A/中_%".to_owned()];
    let a = vec![prefix[0].clone(), "aa".into(), "".into()];
    let b = vec![prefix[0].clone(), "z".into()];
    for ns in [&a, &b, &vec!["a/中_%".into()]] {
        store.put(ns, "key", json!(true)).await.unwrap();
    }
    assert_eq!(store.get(&a, "key").await.unwrap().unwrap().namespace, a);
    assert_eq!(store.search(&prefix, 0, 10).await.unwrap().len(), 2);
    assert_eq!(store.list_namespaces(&prefix, 0, 1).await.unwrap(), [a]);
    assert_eq!(store.list_namespaces(&prefix, 1, 10).await.unwrap(), [b]);
}

async fn concurrent_appends(cp: &dyn Checkpointer) {
    let writes = (0..12).map(|i| {
        let batch = (0..2)
            .map(|j| {
                CheckpointMessage::new(
                    format!("batch-{i}-{j}"),
                    "parallel",
                    "run",
                    0,
                    Message::user("test"),
                    100,
                )
            })
            .collect();
        cp.append("parallel", batch)
    });
    futures_util::future::try_join_all(writes).await.unwrap();
    let rows = cp.load("parallel").await.unwrap();
    assert_eq!(rows.len(), 24);
    for (i, row) in rows.iter().enumerate() {
        assert_eq!(row.seq, i as u64);
    }
    for pair in rows.as_chunks::<2>().0 {
        assert_eq!(
            pair[0].id.strip_suffix("-0").unwrap(),
            pair[1].id.strip_suffix("-1").unwrap()
        );
    }
}

#[cfg(feature = "persistence-mysql")]
#[tokio::test]
#[ignore = "requires an empty disposable MySQL database"]
async fn mysql_checkpoint_round_trip_and_concurrency() {
    let cp =
        golden_agent::MySqlCheckpointer::connect(&std::env::var("GOLDEN_TEST_MYSQL_URL").unwrap())
            .await
            .unwrap();
    cp.migrate().await.unwrap();
    cp.migrate().await.unwrap();
    write_turn(&cp).await;
    check_turn(&cp).await;
    concurrent_appends(&cp).await;
    let store = golden_agent::MySqlStore::connect(&std::env::var("GOLDEN_TEST_MYSQL_URL").unwrap())
        .await
        .unwrap();
    store.migrate().await.unwrap();
    write_items(&store).await;
    check_items(&store).await;
}

#[cfg(feature = "persistence-postgres")]
#[tokio::test]
#[ignore = "requires an empty disposable PostgreSQL database"]
async fn postgres_persistence_round_trip_and_concurrency() {
    let url = std::env::var("GOLDEN_TEST_POSTGRES_URL").unwrap();
    let cp = golden_agent::PostgresCheckpointer::connect(&url)
        .await
        .unwrap();
    cp.migrate().await.unwrap();
    cp.migrate().await.unwrap();
    write_turn(&cp).await;
    check_turn(&cp).await;
    concurrent_appends(&cp).await;
    let store = golden_agent::PostgresStore::connect(&url).await.unwrap();
    store.migrate().await.unwrap();
    write_items(&store).await;
    check_items(&store).await;
}
