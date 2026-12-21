use crate::Error;
use crate::checkpointer::CheckpointMessage;
use crate::llm::chat::Role;

/// A connection pool for one of the supported SQL databases.
#[derive(Clone, Copy)]
pub(crate) enum DatabasePool<'a> {
    #[cfg(feature = "persistence-mysql")]
    MySql(&'a sqlx::MySqlPool),
    #[cfg(feature = "persistence-postgres")]
    Postgres(&'a sqlx::PgPool),
    #[cfg(feature = "persistence-sqlite")]
    Sqlite(&'a sqlx::SqlitePool),
}

/// A transaction for one of the supported SQL databases.
pub(crate) enum DatabaseTransaction<'a, 'c> {
    #[cfg(feature = "persistence-mysql")]
    MySql(&'a mut sqlx::Transaction<'c, sqlx::MySql>),
    #[cfg(feature = "persistence-postgres")]
    Postgres(&'a mut sqlx::Transaction<'c, sqlx::Postgres>),
    #[cfg(feature = "persistence-sqlite")]
    Sqlite(&'a mut sqlx::Transaction<'c, sqlx::Sqlite>),
}

/// Executes the statements in a database schema definition.
///
/// Statements are executed in order and the whole schema is idempotent, so
/// calling this again on an existing database upgrades it.
pub(crate) async fn migrate(pool: DatabasePool<'_>, ddl: &'static str) -> Result<(), Error> {
    for statement in ddl.split(';').map(str::trim).filter(|sql| !sql.is_empty()) {
        if let Some(error) = execute(pool, statement).await.err() {
            // Re-running the migration re-executes additive `ALTER TABLE ADD
            // COLUMN` statements, which fail once the column exists.
            if !is_duplicate_column(&error) {
                return Err(error);
            }
        }
    }
    Ok(())
}

/// Executes one schema statement.
async fn execute(pool: DatabasePool<'_>, statement: &str) -> Result<(), Error> {
    // Statements come from the crate's own DDL files, so they are safe to
    // run as dynamic SQL.
    let statement = sqlx::AssertSqlSafe(statement.to_string());
    match pool {
        #[cfg(feature = "persistence-mysql")]
        DatabasePool::MySql(pool) => sqlx::query(statement).execute(pool).await.map(|_| ()),
        #[cfg(feature = "persistence-postgres")]
        DatabasePool::Postgres(pool) => sqlx::query(statement).execute(pool).await.map(|_| ()),
        #[cfg(feature = "persistence-sqlite")]
        DatabasePool::Sqlite(pool) => sqlx::query(statement).execute(pool).await.map(|_| ()),
    }
    .map_err(persistence)
}

/// Whether an error means the column an `ALTER TABLE` tried to add already
/// exists, so the migration can be treated as applied.
fn is_duplicate_column(error: &Error) -> bool {
    let Error::Persistence { message } = error else {
        return false;
    };
    let message = message.to_ascii_lowercase();
    message.contains("duplicate column")
        || message.contains("column already exists")
        || message.contains("duplicate_column_name")
}

/// Returns the next sequence number for a thread.
pub(crate) async fn next_seq(
    tx: DatabaseTransaction<'_, '_>,
    thread_id: &str,
) -> Result<u64, Error> {
    let max_seq: Option<i64> = match tx {
        #[cfg(feature = "persistence-mysql")]
        DatabaseTransaction::MySql(tx) => {
            // Serialize appends before reading MAX, including the first append to an empty thread.
            sqlx::query("INSERT INTO message_thread_locks (thread_id) VALUES (?) ON DUPLICATE KEY UPDATE thread_id = thread_id")
                .bind(thread_id)
                .execute(&mut **tx)
                .await
                .map_err(persistence)?;
            sqlx::query_scalar("SELECT MAX(seq) FROM messages WHERE thread_id = ?")
                .bind(thread_id)
                .fetch_optional(&mut **tx)
                .await
        }
        #[cfg(feature = "persistence-postgres")]
        DatabaseTransaction::Postgres(tx) => {
            // Serialize appends before reading MAX, including the first append to an empty thread.
            sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
                .bind(thread_id)
                .execute(&mut **tx)
                .await
                .map_err(persistence)?;
            sqlx::query_scalar("SELECT MAX(seq) FROM messages WHERE thread_id = $1")
                .bind(thread_id)
                .fetch_optional(&mut **tx)
                .await
        }
        #[cfg(feature = "persistence-sqlite")]
        DatabaseTransaction::Sqlite(tx) => {
            sqlx::query_scalar("SELECT MAX(seq) FROM messages WHERE thread_id = ?")
                .bind(thread_id)
                .fetch_optional(&mut **tx)
                .await
        }
    }
    .map_err(persistence)?
    .flatten();

    Ok(max_seq.map_or(0, |max| (max + 1) as u64))
}

macro_rules! insert_message {
    ($tx:expr, $sql:expr, $message:expr, $content:expr, $tool_calls:expr) => {
        sqlx::query($sql)
            .bind(&$message.id)
            .bind(&$message.thread_id)
            .bind(&$message.run_id)
            .bind($message.seq as i64)
            .bind(role_str($message.role))
            .bind($content)
            .bind($tool_calls)
            .bind(&$message.tool_call_id)
            .bind(&$message.reasoning)
            .bind(&$message.reasoning_signature)
            .bind($message.created_at)
            .bind($message.is_context)
            .bind(&$message.name)
            .execute(&mut **$tx)
            .await
            .map(|_| ())
    };
}

/// Inserts a message using the target database's placeholder syntax.
pub(crate) async fn insert_message(
    tx: DatabaseTransaction<'_, '_>,
    message: &CheckpointMessage,
) -> Result<(), Error> {
    let content = content_json(message)?;
    let tool_calls = tool_calls_json(message)?;

    match tx {
        #[cfg(feature = "persistence-mysql")]
        DatabaseTransaction::MySql(tx) => insert_message!(
            tx,
            "INSERT INTO messages (id, thread_id, run_id, seq, role, content, tool_calls, \
             tool_call_id, reasoning, reasoning_signature, created_at, is_context, name) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            message,
            content,
            tool_calls
        ),
        #[cfg(feature = "persistence-postgres")]
        DatabaseTransaction::Postgres(tx) => insert_message!(
            tx,
            "INSERT INTO messages (id, thread_id, run_id, seq, role, content, tool_calls, \
             tool_call_id, reasoning, reasoning_signature, created_at, is_context, name) \
             VALUES ($1, $2, $3, $4, $5, $6::text::jsonb, $7::text::jsonb, $8, $9, $10, $11, $12, $13)",
            message,
            content,
            tool_calls
        ),
        #[cfg(feature = "persistence-sqlite")]
        DatabaseTransaction::Sqlite(tx) => insert_message!(
            tx,
            "INSERT INTO messages (id, thread_id, run_id, seq, role, content, tool_calls, \
             tool_call_id, reasoning, reasoning_signature, created_at, is_context, name) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            message,
            content,
            tool_calls
        ),
    }
    .map_err(persistence)?;

    Ok(())
}

/// Maps any displayable error into [`Error::Persistence`].
pub(crate) fn persistence(err: impl std::fmt::Display) -> Error {
    Error::Persistence {
        message: err.to_string(),
    }
}

/// A message row as stored in the `messages` table.
#[derive(sqlx::FromRow)]
pub(crate) struct MessageRow {
    pub id: String,
    pub thread_id: String,
    pub run_id: String,
    pub seq: i64,
    pub role: String,
    pub name: Option<String>,
    pub content: String,
    pub tool_calls: Option<String>,
    pub tool_call_id: Option<String>,
    pub reasoning: Option<String>,
    pub reasoning_signature: Option<String>,
    pub created_at: i64,
    pub is_context: bool,
}

/// Reconstructs a [`CheckpointMessage`] from its stored row.
pub(crate) fn row_to_message(row: MessageRow) -> Result<CheckpointMessage, Error> {
    let MessageRow {
        id,
        thread_id,
        run_id,
        seq,
        role,
        name,
        content,
        tool_calls,
        tool_call_id,
        reasoning,
        reasoning_signature,
        created_at,
        is_context,
    } = row;
    Ok(CheckpointMessage {
        id,
        thread_id,
        run_id,
        seq: seq as u64,
        role: parse_role(&role)?,
        name,
        content: serde_json::from_str(&content).map_err(persistence)?,
        tool_calls: match tool_calls {
            Some(json) => serde_json::from_str(&json).map_err(persistence)?,
            None => Vec::new(),
        },
        tool_call_id,
        reasoning,
        reasoning_signature,
        created_at,
        is_context,
    })
}

/// Parses the stored role name back into a [`Role`].
pub(crate) fn parse_role(s: &str) -> Result<Role, Error> {
    match s {
        "system" => Ok(Role::System),
        "user" => Ok(Role::User),
        "assistant" => Ok(Role::Assistant),
        "tool" => Ok(Role::Tool),
        other => Err(persistence(format!("unknown role: {other}"))),
    }
}

/// The stored role name.
pub(crate) fn role_str(role: Role) -> &'static str {
    match role {
        Role::System => "system",
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::Tool => "tool",
    }
}

/// The `content` column value of a message.
pub(crate) fn content_json(message: &CheckpointMessage) -> Result<String, Error> {
    serde_json::to_string(&message.content).map_err(persistence)
}

/// The `tool_calls` column value of a message.
pub(crate) fn tool_calls_json(message: &CheckpointMessage) -> Result<String, Error> {
    serde_json::to_string(&message.tool_calls).map_err(persistence)
}
