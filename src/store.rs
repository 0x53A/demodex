mod conversation;

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value,json};
use std::{path::Path, sync::{Mutex, Arc}};

pub use demodex_protocol::Target;

pub use demodex_protocol::Environment;

pub use demodex_protocol::Session;

pub use demodex_protocol::Sandbox;

pub use demodex_protocol::Event;

pub use demodex_protocol::Pending;

// Bounded LRU projections survive session switches and advance from their last
// event. Eviction never invalidates fixed high-water pagination cursors.
struct ConversationProjection {
    id: String,
    through: i64,
    event_count: u64,
    items: Vec<Value>,
    sizes: Vec<usize>,
}
pub struct Store(Mutex<Connection>, Mutex<Vec<Arc<ConversationProjection>>>, Mutex<()>);
const CONVERSATION_PAGE_BYTES: usize = 512 * 1024;
const CONVERSATION_PAGE_ITEMS: usize = 200;
const CONVERSATION_CACHE_BYTES: usize = 256 * 1024 * 1024;
// Keep manual ordering inside the same target/project group as the overview.
fn session_group(session: &Session) -> (String, String) {
    let context = session.presentation.context.as_ref().filter(|c| c.path.starts_with('/'));
    let environment = demodex_protocol::location::preferred(session.targets.iter().map(|t|t.id.as_str()), context.map(|c|c.environment_id.as_str())).unwrap_or("");
    let path = context.filter(|c|c.environment_id == environment).map(|c|c.path.as_str())
        .or_else(||session.targets.iter().find(|t|t.id == environment).map(|t|t.cwd.as_str())).unwrap_or("");
    (demodex_protocol::location::target_id(environment).into(), path.split('/').filter(|part| !part.is_empty()).collect::<Vec<_>>().join("/"))
}

impl Store {
    pub fn record_uploaded_image(&self, id: &str, path: &str, target: &Target, digest: &str) -> Result<()> {
        self.0.lock().unwrap().execute("INSERT INTO uploaded_images VALUES(?1,?2,?3,?4)", params![id,path,serde_json::to_string(target)?,digest])?;
        Ok(())
    }

    pub fn uploaded_image(&self, id: &str, path: &str) -> Result<Option<(Target, String)>> {
        let row: Option<(String,String)> = self.0.lock().unwrap().query_row("SELECT target,digest FROM uploaded_images WHERE session_id=?1 AND path=?2", params![id,path], |r| Ok((r.get(0)?,r.get(1)?))).optional()?;
        row.map(|(target,digest)| Ok((serde_json::from_str(&target)?,digest))).transpose()
    }

    pub fn runtime_features(&self) -> Result<std::collections::BTreeMap<String, bool>> {
        let connection = self.0.lock().unwrap();
        let mut statement = connection.prepare("SELECT name, enabled FROM runtime_features ORDER BY name")?;
        Ok(statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn set_runtime_feature(&self, name: &str, enabled: Option<bool>) -> Result<()> {
        let connection = self.0.lock().unwrap();
        if let Some(enabled) = enabled {
            connection.execute("INSERT INTO runtime_features VALUES(?1, ?2) ON CONFLICT(name) DO UPDATE SET enabled=excluded.enabled", params![name, enabled])?;
        } else {
            connection.execute("DELETE FROM runtime_features WHERE name=?1", [name])?;
        }
        Ok(())
    }

    pub fn save_prompt(&self, id: &str, text: &str) -> Result<()> {
        self.0.lock().unwrap().execute("INSERT INTO session_prompt VALUES(?1,?2)", params![id, text])?;
        Ok(())
    }

    pub fn prompt(&self, id: &str) -> Result<Option<String>> {
        Ok(self.0.lock().unwrap().query_row("SELECT text FROM session_prompt WHERE session_id=?1", [id], |row| row.get(0)).optional()?)
    }

    pub fn open(path: &Path) -> Result<Self> {
        let connection = Connection::open(path)?;
        connection.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON; PRAGMA busy_timeout=5000;
             CREATE TABLE IF NOT EXISTS sessions (
               id TEXT PRIMARY KEY, name TEXT NOT NULL, endpoint TEXT NOT NULL,
               thread_id TEXT, targets TEXT NOT NULL, status TEXT NOT NULL,
               error TEXT, created INTEGER NOT NULL DEFAULT (unixepoch()));
             CREATE TABLE IF NOT EXISTS ssh_targets (id TEXT PRIMARY KEY, config TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS runtime_features (name TEXT PRIMARY KEY, enabled INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS matrix_rooms (
               server TEXT NOT NULL, name TEXT NOT NULL, alias TEXT NOT NULL, room_id TEXT,
               PRIMARY KEY(server,name), UNIQUE(server,alias), UNIQUE(server,room_id));
             CREATE TABLE IF NOT EXISTS session_ssh_targets (target_id TEXT PRIMARY KEY REFERENCES ssh_targets(id) ON DELETE CASCADE, session_id TEXT NOT NULL REFERENCES sessions(id));
             CREATE TABLE IF NOT EXISTS containers (id TEXT PRIMARY KEY, name TEXT NOT NULL, image TEXT NOT NULL, memory_mib INTEGER NOT NULL, cpus INTEGER NOT NULL, status TEXT NOT NULL, error TEXT, engine TEXT NOT NULL DEFAULT 'docker');
             CREATE TABLE IF NOT EXISTS execution_targets (id TEXT PRIMARY KEY, name TEXT NOT NULL, url TEXT NOT NULL, cwd TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS session_targets (session_id TEXT PRIMARY KEY REFERENCES sessions(id), selection TEXT NOT NULL, pending INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE IF NOT EXISTS staged_session_targets (session_id TEXT PRIMARY KEY REFERENCES sessions(id), selection TEXT NOT NULL, targets TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS uploaded_images (session_id TEXT NOT NULL REFERENCES sessions(id), path TEXT NOT NULL, target TEXT NOT NULL, digest TEXT NOT NULL, PRIMARY KEY(session_id,path));
             CREATE TABLE IF NOT EXISTS file_executor_hosts (executor TEXT PRIMARY KEY, endpoint TEXT NOT NULL, target TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS message_files (session_id TEXT NOT NULL REFERENCES sessions(id), item_id TEXT NOT NULL, targets TEXT NOT NULL, files TEXT NOT NULL, PRIMARY KEY(session_id,item_id));
             CREATE TABLE IF NOT EXISTS events (
               seq INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL REFERENCES sessions(id),
               at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')), message TEXT NOT NULL);
             CREATE INDEX IF NOT EXISTS events_session ON events(session_id,seq);
             CREATE INDEX IF NOT EXISTS events_user_message ON events(session_id,seq) WHERE json_extract(message,'$.method') IN ('demodex/promptAccepted','demodex/promptSteered','demodex/promptQueued');
             CREATE TABLE IF NOT EXISTS pending (
               key TEXT PRIMARY KEY, session_id TEXT NOT NULL REFERENCES sessions(id),
               generation TEXT NOT NULL, rpc_id TEXT NOT NULL, method TEXT NOT NULL,
               params TEXT NOT NULL, state TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS environments (
               id TEXT PRIMARY KEY, name TEXT NOT NULL, memory_mib INTEGER NOT NULL,
               cpus INTEGER NOT NULL, internet INTEGER NOT NULL, status TEXT NOT NULL, error TEXT);
             CREATE TABLE IF NOT EXISTS session_environment (
               session_id TEXT PRIMARY KEY REFERENCES sessions(id),
               environment_id TEXT NOT NULL REFERENCES environments(id));
             CREATE TABLE IF NOT EXISTS runtime_sessions (session_id TEXT PRIMARY KEY REFERENCES sessions(id));
             CREATE TABLE IF NOT EXISTS terminal_sessions (
               session_id TEXT PRIMARY KEY REFERENCES sessions(id),
               environment_id TEXT NOT NULL,
               cwd TEXT NOT NULL, state TEXT NOT NULL, exit_status INTEGER, conversation TEXT, started_at TEXT);
             CREATE TABLE IF NOT EXISTS acp_sessions (
               session_id TEXT PRIMARY KEY REFERENCES sessions(id),
               environment_id TEXT NOT NULL,
               cwd TEXT NOT NULL, acp_session_id TEXT, model TEXT, mode TEXT,
               skip_permissions INTEGER NOT NULL DEFAULT 0,
               mcp_servers TEXT NOT NULL DEFAULT '[]');
             CREATE TABLE IF NOT EXISTS host_sessions (
               session_id TEXT PRIMARY KEY REFERENCES sessions(id));
             CREATE TABLE IF NOT EXISTS session_settings (
               session_id TEXT PRIMARY KEY REFERENCES sessions(id), sandbox TEXT, effective_sandbox TEXT);
             CREATE TABLE IF NOT EXISTS command_receipts (
               id TEXT PRIMARY KEY, operation TEXT NOT NULL, response TEXT);
             CREATE TABLE IF NOT EXISTS session_presentation (
               session_id TEXT PRIMARY KEY REFERENCES sessions(id), value TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS session_usage (
               session_id TEXT PRIMARY KEY REFERENCES sessions(id), value TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS session_order (
               session_id TEXT PRIMARY KEY REFERENCES sessions(id), starred INTEGER NOT NULL DEFAULT 0, position INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS session_archive (
               session_id TEXT PRIMARY KEY REFERENCES sessions(id));
             CREATE TABLE IF NOT EXISTS session_model (
               session_id TEXT PRIMARY KEY REFERENCES sessions(id), selection TEXT, effective TEXT);
             CREATE TABLE IF NOT EXISTS prompt_settings (id TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS session_prompt (
               session_id TEXT PRIMARY KEY REFERENCES sessions(id), text TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS context_tool_receipts (
               id TEXT PRIMARY KEY, session_id TEXT NOT NULL REFERENCES sessions(id),
               thread_id TEXT NOT NULL, call_id TEXT NOT NULL, request TEXT NOT NULL,
               response TEXT NOT NULL, UNIQUE(session_id,thread_id,call_id));
             UPDATE environments SET status='stopped', error=NULL;
             UPDATE containers SET status='stopped', error=NULL;
             UPDATE sessions SET status='disconnected', error=NULL;
             UPDATE terminal_sessions SET state='unknown' WHERE state<>'stopped';
             UPDATE pending SET state='unavailable' WHERE state IN ('pending','responding','delivered');",
        )?;
        crate::notifications::initialize(&connection)?;
        crate::bug_reports::initialize(&connection)?;
        crate::speech::initialize(&connection)?;
        connection.execute("INSERT INTO session_order(session_id,position) SELECT id, (SELECT COALESCE(MAX(position),0) FROM session_order) + ROW_NUMBER() OVER (ORDER BY created,id) FROM sessions WHERE id NOT IN (SELECT session_id FROM session_order)", [])?;
        let has_engine = connection.prepare("PRAGMA table_info(containers)")?
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<rusqlite::Result<Vec<_>>>()?.iter().any(|column| column == "engine");
        if !has_engine {
            connection.execute("ALTER TABLE containers ADD COLUMN engine TEXT NOT NULL DEFAULT 'docker'", [])?;
        }
        let environment_columns = connection.prepare("PRAGMA table_info(environments)")?
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        // Existing VMs keep their behavior: no packages, shares or keyring. The host
        // cache only adds a forwarded address, so it is enabled for them as well.
        if !environment_columns.iter().any(|column| column == "config") {
            connection.execute("ALTER TABLE environments ADD COLUMN config TEXT NOT NULL DEFAULT '{}'", [])?;
        }
        let terminal_columns = connection.prepare("PRAGMA table_info(terminal_sessions)")?
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if !terminal_columns.iter().any(|column| column == "started_at") {
            connection.execute("ALTER TABLE terminal_sessions ADD COLUMN started_at TEXT", [])?;
        }
        if !terminal_columns.iter().any(|column| column == "activity") {
            connection.execute("ALTER TABLE terminal_sessions ADD COLUMN activity TEXT", [])?;
        }
        let acp_columns = connection.prepare("PRAGMA table_info(acp_sessions)")?
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if !acp_columns.iter().any(|column| column == "skip_permissions") {
            connection.execute("ALTER TABLE acp_sessions ADD COLUMN skip_permissions INTEGER NOT NULL DEFAULT 0", [])?;
        }
        if !environment_columns.iter().any(|column| column == "pin") {
            connection.execute("ALTER TABLE environments ADD COLUMN pin TEXT", [])?;
        }
        // Add identities to existing data without replacing sessions or history.
        let ids = connection.prepare("SELECT id FROM sessions WHERE id NOT IN (SELECT session_id FROM session_presentation)")?
            .query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        for id in ids {
            connection.execute(
                "INSERT INTO session_presentation VALUES(?1,?2)",
                params![
                    id,
                    serde_json::to_string(&crate::session_context::generate_presentation())?
                ],
            )?;
        }
        // Recover the last report already in persisted history on first upgrade.
        let usage_ids = connection
            .prepare(
                "SELECT id FROM sessions WHERE id NOT IN (SELECT session_id FROM session_usage) OR id IN (SELECT session_id FROM session_usage WHERE json_type(value,'$.input_tokens') IS NULL)",
            )?
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for id in usage_ids {
            let report: Option<(String,Option<i64>)> = connection.query_row(
                "SELECT message,unixepoch(at) FROM events WHERE session_id=?1 AND json_extract(message,'$.method')='thread/tokenUsage/updated' ORDER BY seq DESC LIMIT 1",
                [&id], |r|Ok((r.get(0)?,r.get(1)?))).optional()?;
            if let Some((message, at)) = report {
                let message: Value = serde_json::from_str(&message)?;
                let mut usage = crate::usage::context(&message["params"]["tokenUsage"]);
                usage["reported_at"] = serde_json::json!(at);
                connection.execute(
                    "INSERT INTO session_usage VALUES(?1,?2) ON CONFLICT(session_id) DO UPDATE SET value=json_set(excluded.value,'$.reported_at',json_extract(session_usage.value,'$.reported_at'))",
                    params![id, usage.to_string()],
                )?;
            }
        }
        conversation::initialize(&connection)?;
        let store = Self(Mutex::new(connection), Mutex::new(Vec::new()), Mutex::new(()));
        // Interrupted checks are durable unknown outcomes, never replayed.
        let interrupted = store.lock()?.prepare("SELECT session_id,item_id,files FROM message_files WHERE files LIKE '%\"pending\"%'")?
            .query_map([], |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (id,item,encoded) in interrupted {
            let mut files: Vec<demodex_protocol::MessageFile> = serde_json::from_str(&encoded)?;
            for file in &mut files { for check in &mut file.checks {
                if check.state == "pending" { check.state="not-checked".into(); check.error=Some("Check interrupted by daemon restart; not retried".into()); }
            }}
            store.finish_message_files(&id,&item,&files)?;
        }
        for session in store.list()? {
            store.ensure_target_selection(&session.id)?;
        }
        Ok(store)
    }

    pub(crate) fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>> {
        self.0
            .lock()
            .map_err(|_| anyhow::anyhow!("database lock poisoned"))
    }

    pub fn receipt(&self, id: &str) -> Result<Option<(String, Option<String>)>> {
        Ok(self
            .lock()?
            .query_row(
                "SELECT operation,response FROM command_receipts WHERE id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    pub fn begin_command(&self, id: &str, operation: &str) -> Result<()> {
        self.lock()?.execute(
            "INSERT INTO command_receipts(id,operation) VALUES(?1,?2)",
            params![id, operation],
        )?;
        Ok(())
    }

    pub fn finish_command(&self, id: &str, response: &str) -> Result<()> {
        self.lock()?.execute(
            "UPDATE command_receipts SET response=?2 WHERE id=?1",
            params![id, response],
        )?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn environment_create(
        &self,
        name: &str,
        memory_mib: u32,
        cpus: u16,
        internet: bool,
        config: &demodex_protocol::EnvironmentConfig,
        pin: Option<&demodex_protocol::NixpkgsPin>,
    ) -> Result<Environment> {
        let id = uuid::Uuid::new_v4().to_string();
        self.lock()?.execute(
            "INSERT INTO environments(id,name,memory_mib,cpus,internet,status,error,config,pin) VALUES(?1,?2,?3,?4,?5,'stopped',NULL,?6,?7)",
            params![id, name, memory_mib, cpus, internet, serde_json::to_string(config)?, pin.map(serde_json::to_string).transpose()?],
        )?;
        self.environment(&id)
    }
    pub fn environment_configure(
        &self,
        id: &str,
        config: &demodex_protocol::EnvironmentConfig,
        pin: Option<&demodex_protocol::NixpkgsPin>,
    ) -> Result<()> {
        let changed = self.lock()?.execute(
            "UPDATE environments SET config=?2,pin=?3 WHERE id=?1",
            params![id, serde_json::to_string(config)?, pin.map(serde_json::to_string).transpose()?],
        )?;
        ensure!(changed == 1, "environment not found");
        Ok(())
    }
    pub fn environments(&self) -> Result<Vec<Environment>> {
        let db = self.lock()?;
        let mut query = db.prepare(
            "SELECT id,name,memory_mib,cpus,internet,status,error,config,pin FROM environments ORDER BY rowid",
        )?;
        let rows = query
            .query_map([], |r| {
                Ok((
                    Environment {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        memory_mib: r.get(2)?,
                        cpus: r.get(3)?,
                        internet: r.get(4)?,
                        status: r.get(5)?,
                        error: r.get(6)?,
                        config: Default::default(),
                        pin: None,
                        running_shares: None,
                    },
                    r.get::<_, String>(7)?,
                    r.get::<_, Option<String>>(8)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows.into_iter()
            .map(|(mut environment, config, pin)| {
                environment.config = serde_json::from_str(&config).context("invalid saved VM configuration")?;
                environment.pin = pin.map(|pin| serde_json::from_str(&pin)).transpose().context("invalid saved nixpkgs pin")?;
                Ok(environment)
            })
            .collect()
    }
    pub fn environment(&self, id: &str) -> Result<Environment> {
        self.environments()?
            .into_iter()
            .find(|e| e.id == id)
            .context("environment not found")
    }
    pub fn environment_status(&self, id: &str, status: &str, error: Option<&str>) -> Result<()> {
        self.lock()?.execute(
            "UPDATE environments SET status=?2,error=?3 WHERE id=?1",
            params![id, status, error],
        )?;
        Ok(())
    }
    #[cfg(test)]
    pub fn bind_environment(&self, session: &str, environment: &str) -> Result<()> {
        self.lock()?.execute(
            "INSERT INTO session_environment VALUES(?1,?2)",
            params![session, environment],
        )?;
        Ok(())
    }
    pub fn session_environment(&self, session: &str) -> Result<Option<String>> {
        Ok(self
            .lock()?
            .query_row(
                "SELECT environment_id FROM session_environment WHERE session_id=?1",
                [session],
                |r| r.get(0),
            )
            .optional()?)
    }
    pub fn retarget(&self, session: &str, endpoint: &str, targets: &[Target]) -> Result<()> {
        self.lock()?.execute(
            "UPDATE sessions SET endpoint=?2,targets=?3 WHERE id=?1",
            params![session, endpoint, serde_json::to_string(targets)?],
        )?;
        Ok(())
    }
    #[cfg(test)]
    pub fn bind_host(&self, session: &str) -> Result<()> {
        self.lock()?
            .execute("INSERT INTO host_sessions VALUES(?1)", [session])?;
        Ok(())
    }
    pub fn host_sessions(&self) -> Result<Vec<String>> {
        let db = self.lock()?;
        let mut query = db.prepare("SELECT session_id FROM host_sessions")?;
        Ok(query
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn create(
        &self,
        name: &str,
        endpoint: &str,
        targets: &[Target],
        thread_id: Option<&str>,
    ) -> Result<Session> {
        self.create_attached(name, endpoint, targets, thread_id, None)
    }

    pub fn create_attached(
        &self,
        name: &str,
        endpoint: &str,
        targets: &[Target],
        thread_id: Option<&str>,
        attachment: Option<&crate::targets::Selection>,
    ) -> Result<Session> {
        self.create_initial(name, endpoint, targets, thread_id, attachment, None)
    }

    pub fn create_selected(
        &self,
        name: &str,
        endpoint: &str,
        targets: &[Target],
        selection: &[crate::targets::Selection],
        sandbox: Option<Sandbox>,
    ) -> Result<Session> {
        self.create_initial(
            name,
            endpoint,
            targets,
            None,
            None,
            Some((selection, sandbox)),
        )
    }

    pub fn uses_runtime(&self, id: &str) -> Result<bool> {
        Ok(self.lock()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM runtime_sessions WHERE session_id=?1)",
            [id],
            |r| r.get(0),
        )?)
    }

    fn create_initial(
        &self,
        name: &str,
        endpoint: &str,
        targets: &[Target],
        thread_id: Option<&str>,
        attachment: Option<&crate::targets::Selection>,
        selected: Option<(&[crate::targets::Selection], Option<Sandbox>)>,
    ) -> Result<Session> {
        let id = uuid::Uuid::new_v4().to_string();
        let mut db = self.lock()?;
        let tx = db.transaction()?;
        tx.execute("INSERT INTO sessions(id,name,endpoint,targets,thread_id,status) VALUES(?1,?2,?3,?4,?5,'disconnected')",
            params![id, name, endpoint, serde_json::to_string(targets)?, thread_id])?;
        if thread_id.is_none() {
            // Copy defaults in the creation transaction; imports and old rows are untouched.
            let defaults: Option<String> = tx.query_row("SELECT value FROM prompt_settings WHERE id='plugins-defaults'", [], |r|r.get(0)).optional()?;
            if let Some(defaults) = defaults {
                let value: Value = serde_json::from_str(&defaults)?;
                let disabled = crate::plugin_settings::disabled(&value)?;
                tx.execute("INSERT INTO prompt_settings VALUES(?1,?2)", params![format!("plugins/{id}"),json!({"revision":0,"disabled":disabled}).to_string()])?;
            }
        }
        tx.execute("INSERT INTO session_order(session_id,position) VALUES(?1,(SELECT COALESCE(MAX(position),0)+1 FROM session_order))", [&id])?;
        tx.execute(
            "INSERT INTO session_presentation VALUES(?1,?2)",
            params![
                id,
                serde_json::to_string(&crate::session_context::generate_presentation())?
            ],
        )?;
        if let Some(attachment) = attachment {
            // Publish the session and its initial managed selection atomically.
            // Concurrent snapshots must never migrate a half-created host/VM
            // session as an external executor or an empty selection.
            if attachment.id == "host" {
                tx.execute("INSERT INTO host_sessions VALUES(?1)", [&id])?;
            } else {
                let vm = attachment
                    .id
                    .strip_prefix("vm-")
                    .context("Invalid managed attachment")?;
                tx.execute(
                    "INSERT INTO session_environment VALUES(?1,?2)",
                    params![id, vm],
                )?;
            }
            tx.execute(
                "INSERT INTO session_targets VALUES(?1,?2,0)",
                params![id, serde_json::to_string(&[attachment])?],
            )?;
        }
        if let Some((selection, sandbox)) = selected {
            tx.execute("INSERT INTO runtime_sessions VALUES(?1)", [&id])?;
            tx.execute(
                "INSERT INTO session_targets VALUES(?1,?2,0)",
                params![id, serde_json::to_string(selection)?],
            )?;
            tx.execute(
                "INSERT INTO session_settings(session_id,sandbox) VALUES(?1,?2)",
                params![id, sandbox.map(|v| serde_json::to_string(&v)).transpose()?],
            )?;
        }
        tx.commit()?;
        drop(db);
        self.get(&id)
    }

    pub fn sandbox(&self, id: &str, sandbox: Option<Sandbox>) -> Result<()> {
        self.lock()?.execute("INSERT INTO session_settings(session_id,sandbox) VALUES(?1,?2) ON CONFLICT(session_id) DO UPDATE SET sandbox=excluded.sandbox,effective_sandbox=NULL",
            params![id,sandbox.map(|s|serde_json::to_string(&s)).transpose()?])?;
        Ok(())
    }
    pub fn effective_sandbox(&self, id: &str, sandbox: &Value) -> Result<()> {
        self.lock()?.execute("INSERT INTO session_settings(session_id,effective_sandbox) VALUES(?1,?2) ON CONFLICT(session_id) DO UPDATE SET effective_sandbox=excluded.effective_sandbox",
            params![id, sandbox.to_string()])?;
        Ok(())
    }

    pub fn list(&self) -> Result<Vec<Session>> {
        let db = self.lock()?;
        Self::list_from(&db)
    }

    fn list_from(db: &Connection) -> Result<Vec<Session>> {
        let mut query = db.prepare("SELECT id,name,endpoint,thread_id,targets,status,error,sandbox,effective_sandbox,session_presentation.value, EXISTS(SELECT 1 FROM session_archive WHERE session_id=sessions.id), (SELECT value FROM session_usage WHERE session_id=sessions.id), session_order.starred, session_order.position, (SELECT at FROM events WHERE session_id=sessions.id AND json_extract(message,'$.method') IN ('demodex/promptAccepted','demodex/promptSteered','demodex/promptQueued') ORDER BY seq DESC LIMIT 1) FROM sessions LEFT JOIN session_settings ON sessions.id=session_settings.session_id JOIN session_presentation ON sessions.id=session_presentation.session_id JOIN session_order ON sessions.id=session_order.session_id ORDER BY session_order.position,created,id")?;
        let rows = query.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, Option<String>>(6)?,
                row.get::<_, Option<String>>(7)?,
                row.get::<_, Option<String>>(8)?,
                row.get::<_, String>(9)?,
                row.get::<_, bool>(10)?,
                row.get::<_, Option<String>>(11)?,
                row.get::<_, bool>(12)?,
                row.get::<_, i64>(13)?,
                row.get::<_, Option<String>>(14)?,
            ))
        })?;
        let mut terminals = std::collections::HashMap::new();
        {
            let mut query = db.prepare("SELECT session_id,environment_id,cwd,state,exit_status,conversation,activity FROM terminal_sessions")?;
            for row in query.query_map([], |r| {
                Ok((r.get::<_, String>(0)?, demodex_protocol::TerminalSession {
                    environment_id: r.get(1)?,
                    cwd: r.get(2)?,
                    state: r.get(3)?,
                    exit_status: r.get(4)?,
                    conversation: r.get(5)?,
                    activity: r.get(6)?,
                }))
            })? {
                let (id, terminal) = row?;
                terminals.insert(id, terminal);
            }
        }
        let mut acps = std::collections::HashMap::new();
        {
            let mut query = db.prepare("SELECT session_id,environment_id,cwd,acp_session_id,model,mode,skip_permissions,mcp_servers FROM acp_sessions")?;
            for row in query.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, bool>(6)?,
                    r.get::<_, String>(7)?,
                ))
            })? {
                let (id, environment_id, cwd, acp_session_id, model, mode, skip_permissions, mcp_servers) = row?;
                acps.insert(id, demodex_protocol::AcpSession {
                    environment_id,
                    cwd,
                    acp_session_id,
                    model,
                    mode,
                    skip_permissions,
                    mcp_servers: serde_json::from_str(&mcp_servers)?,
                });
            }
        }
        rows.map(|row| {
            let (
                id,
                name,
                endpoint,
                thread_id,
                targets,
                status,
                error,
                sandbox,
                effective_sandbox,
                presentation,
                archived,
                context_usage,
                starred,
                sort_order,
                last_user_message_at,
            ) = row?;
            Ok(Session {
                archived,
                starred,
                sort_order,
                last_user_message_at,
                context_usage: context_usage
                    .as_deref()
                    .map(serde_json::from_str)
                    .transpose()?
                    .unwrap_or(Value::Null),
                name,
                endpoint,
                thread_id,
                targets: serde_json::from_str(&targets)?,
                status,
                error,
                sandbox: sandbox.as_deref().map(serde_json::from_str).transpose()?,
                effective_sandbox: effective_sandbox
                    .as_deref()
                    .map(serde_json::from_str)
                    .transpose()?,
                presentation: serde_json::from_str(&presentation)?,
                terminal: terminals.remove(&id),
                acp: acps.remove(&id),
                id,
            })
        })
        .collect()
    }

    pub fn create_terminal_session(&self, name: &str, environment_id: &str, cwd: &str) -> Result<Session> {
        let session = self.create(name, crate::terminal::ENDPOINT, &[], None)?;
        self.lock()?.execute(
            "INSERT INTO terminal_sessions(session_id,environment_id,cwd,state) VALUES(?1,?2,?3,'missing')",
            params![session.id, environment_id, cwd],
        )?;
        self.get(&session.id)
    }

    /// Non-archived terminal sessions running in a VM.
    pub fn active_terminal_sessions(&self, environment_id: &str) -> Result<i64> {
        Ok(self.lock()?.query_row(
            "SELECT COUNT(*) FROM terminal_sessions WHERE environment_id=?1 AND session_id NOT IN (SELECT session_id FROM session_archive)",
            [environment_id],
            |r| r.get(0),
        )?)
    }

    /// Group terminal sessions by VM and working directory in the session list.
    pub fn set_terminal_presentation(&self, id: &str, environment_id: &str, cwd: &str) -> Result<()> {
        let mut presentation = self.get(id)?.presentation;
        presentation.context = Some(demodex_protocol::UserVisibleContext { environment_id: format!("vm-{environment_id}"), path: cwd.into() });
        presentation.icon = "⬢".into();
        self.lock()?.execute(
            "UPDATE session_presentation SET value=?2 WHERE session_id=?1",
            params![id, serde_json::to_string(&presentation)?],
        )?;
        Ok(())
    }

    /// Returns whether anything changed.
    pub fn terminal_state(&self, id: &str, state: &str, exit_status: Option<i32>) -> Result<bool> {
        Ok(self.lock()?.execute(
            "UPDATE terminal_sessions SET state=?2,exit_status=?3,activity=CASE WHEN ?2='running' THEN activity END WHERE session_id=?1 AND (state IS NOT ?2 OR exit_status IS NOT ?3)",
            params![id, state, exit_status],
        )? > 0)
    }

    /// A new agy conversation starts now; forget the previous association.
    pub fn terminal_started(&self, id: &str) -> Result<()> {
        self.lock()?.execute(
            "UPDATE terminal_sessions SET started_at=strftime('%Y-%m-%d %H:%M:%S','now'), conversation=NULL WHERE session_id=?1",
            [id],
        )?;
        Ok(())
    }

    /// Terminal sessions in a VM with their last new-conversation start time.
    pub fn terminal_sessions(&self, environment_id: &str) -> Result<Vec<(String, demodex_protocol::TerminalSession, Option<String>)>> {
        let started: std::collections::HashMap<String, Option<String>> = {
            let db = self.lock()?;
            let mut query = db.prepare("SELECT session_id, started_at FROM terminal_sessions WHERE environment_id=?1")?;
            query.query_map([environment_id], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?
        };
        Ok(self
            .list()?
            .into_iter()
            .filter(|s| !s.archived)
            .filter_map(|s| {
                let terminal = s.terminal.filter(|t| t.environment_id == environment_id)?;
                Some((s.id.clone(), terminal, started.get(&s.id).cloned().flatten()))
            })
            .collect())
    }

    pub fn terminal_activity(&self, id: &str, activity: Option<&str>) -> Result<bool> {
        Ok(self.lock()?.execute(
            "UPDATE terminal_sessions SET activity=?2 WHERE session_id=?1 AND activity IS NOT ?2",
            params![id, activity],
        )? > 0)
    }

    pub fn terminal_conversation(&self, id: &str, conversation: &str) -> Result<bool> {
        Ok(self.lock()?.execute(
            "UPDATE terminal_sessions SET conversation=?2 WHERE session_id=?1 AND conversation IS NOT ?2",
            params![id, conversation],
        )? > 0)
    }

    pub fn create_acp_session(
        &self,
        name: &str,
        environment_id: &str,
        cwd: &str,
        mode: Option<&str>,
        skip_permissions: bool,
        mcp_servers: &[demodex_protocol::AcpMcpServer],
    ) -> Result<Session> {
        let session = self.create(name, crate::acp::ENDPOINT, &[], None)?;
        self.lock()?.execute(
            "INSERT INTO acp_sessions(session_id,environment_id,cwd,mode,skip_permissions,mcp_servers) VALUES(?1,?2,?3,?4,?5,?6)",
            params![session.id, environment_id, cwd, mode, skip_permissions, serde_json::to_string(mcp_servers)?],
        )?;
        self.get(&session.id)
    }

    /// Non-archived ACP sessions bound to a VM.
    pub fn active_acp_sessions(&self, environment_id: &str) -> Result<i64> {
        Ok(self.lock()?.query_row(
            "SELECT COUNT(*) FROM acp_sessions WHERE environment_id=?1 AND session_id NOT IN (SELECT session_id FROM session_archive)",
            [environment_id],
            |r| r.get(0),
        )?)
    }

    /// Group ACP sessions by VM and working directory in the session list.
    pub fn set_acp_presentation(&self, id: &str, environment_id: &str, cwd: &str) -> Result<()> {
        let mut presentation = self.get(id)?.presentation;
        presentation.context = Some(demodex_protocol::UserVisibleContext {
            environment_id: format!("vm-{environment_id}"),
            path: cwd.into(),
        });
        presentation.icon = "◈".into();
        self.lock()?.execute(
            "UPDATE session_presentation SET value=?2 WHERE session_id=?1",
            params![id, serde_json::to_string(&presentation)?],
        )?;
        Ok(())
    }

    pub fn acp_session_id(&self, id: &str, acp_session_id: &str) -> Result<()> {
        self.lock()?.execute(
            "UPDATE acp_sessions SET acp_session_id=?2 WHERE session_id=?1",
            params![id, acp_session_id],
        )?;
        Ok(())
    }

    pub fn acp_model(&self, id: &str, model: Option<&str>) -> Result<()> {
        self.lock()?.execute(
            "UPDATE acp_sessions SET model=?2 WHERE session_id=?1",
            params![id, model],
        )?;
        Ok(())
    }

    pub fn acp_mode(&self, id: &str, mode: Option<&str>) -> Result<()> {
        self.lock()?.execute(
            "UPDATE acp_sessions SET mode=?2 WHERE session_id=?1",
            params![id, mode],
        )?;
        Ok(())
    }

    pub fn acp_skip_permissions(&self, id: &str, skip_permissions: bool) -> Result<()> {
        self.lock()?.execute(
            "UPDATE acp_sessions SET skip_permissions=?2 WHERE session_id=?1",
            params![id, skip_permissions],
        )?;
        Ok(())
    }

    pub fn context_usage(&self, id: &str, usage: &Value) -> Result<()> {
        // Resume can repeat an old report without running inference. Do not make
        // a possibly cold prompt appear fresh just because it was reattached.
        self.lock()?.execute("INSERT INTO session_usage VALUES(?1,?2) ON CONFLICT(session_id) DO UPDATE SET value=excluded.value WHERE json_extract(session_usage.value,'$.report_fingerprint') IS NOT json_extract(excluded.value,'$.report_fingerprint')",
            params![id, crate::usage::context(usage).to_string()])?;
        Ok(())
    }

    pub fn star(&self, id: &str, starred: bool) -> Result<()> {
        anyhow::ensure!(self.lock()?.execute("UPDATE session_order SET starred=?2 WHERE session_id=?1", params![id,starred])? == 1, "session not found");
        Ok(())
    }

    pub fn reorder_sessions(&self, expected: &[String], ids: &[String]) -> Result<()> {
        use std::collections::BTreeSet;
        anyhow::ensure!(!expected.is_empty() && expected.len() == ids.len(), "invalid session order");
        let unique: BTreeSet<_> = ids.iter().collect();
        anyhow::ensure!(unique.len() == ids.len() && unique == expected.iter().collect(), "session order must contain each session exactly once");
        let mut db = self.lock()?;
        let tx = db.transaction()?;
        let sessions = Self::list_from(&tx)?;
        let first = sessions.iter().find(|s| s.id == expected[0]).context("session not found")?;
        let group = session_group(first);
        let siblings: Vec<_> = sessions.iter().filter(|s| s.archived == first.archived && s.starred == first.starred && session_group(s) == group).collect();
        anyhow::ensure!(siblings.iter().map(|s| &s.id).eq(expected.iter()), "session group or order changed; refresh before reordering");
        for (id, previous) in ids.iter().zip(siblings) {
            tx.execute("UPDATE session_order SET position=?2 WHERE session_id=?1", params![id,previous.sort_order])?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn move_session(&self, id: &str, neighbor: &str) -> Result<()> {
        let mut db = self.lock()?;
        let tx = db.transaction()?;
        let sessions = Self::list_from(&tx)?;
        let session = sessions.iter().find(|s| s.id == id).context("session not found")?;
        let group = session_group(session);
        let siblings: Vec<_> = sessions.iter().filter(|s| s.archived == session.archived && s.starred == session.starred && session_group(s) == group).collect();
        let index = siblings.iter().position(|s| s.id == id).unwrap();
        let other = siblings.iter().position(|s| s.id == neighbor).context("sessions must be in the same project group and have the same star state")?;
        anyhow::ensure!(index.abs_diff(other) == 1, "session order changed; refresh before moving again");
        tx.execute("UPDATE session_order SET position=?2 WHERE session_id=?1",params![id,siblings[other].sort_order])?;
        tx.execute("UPDATE session_order SET position=?2 WHERE session_id=?1",params![neighbor,session.sort_order])?;
        tx.commit()?;
        Ok(())
    }

    pub fn rename(&self, id: &str, name: &str) -> Result<()> {
        let name = name.trim();
        anyhow::ensure!(!name.is_empty() && name.chars().count() <= 120, "session name must be 1–120 characters");
        self.get(id)?;
        self.lock()?.execute("UPDATE sessions SET name=?2 WHERE id=?1", params![id, name])?;
        Ok(())
    }

    pub fn archive(&self, id: &str, archived: bool) -> Result<()> {
        self.get(id)?;
        let db = self.lock()?;
        if archived {
            db.execute(
                "INSERT OR IGNORE INTO session_archive(session_id) VALUES(?1)",
                [id],
            )?;
        } else {
            db.execute("DELETE FROM session_archive WHERE session_id=?1", [id])?;
        }
        Ok(())
    }

    pub fn get(&self, id: &str) -> Result<Session> {
        self.list()?
            .into_iter()
            .find(|s| s.id == id)
            .context("session not found")
    }

    pub fn enable_context_reporting(&self, id: &str) -> Result<()> {
        let mut presentation = self.get(id)?.presentation;
        presentation.context_reporting = true;
        self.lock()?.execute(
            "UPDATE session_presentation SET value=?2 WHERE session_id=?1",
            params![id, serde_json::to_string(&presentation)?],
        )?;
        Ok(())
    }

    pub fn model_settings(&self, id: &str) -> Result<Value> {
        let values: Option<(Option<String>, Option<String>)> = self
            .lock()?
            .query_row(
                "SELECT selection,effective FROM session_model WHERE session_id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (selection, effective) = values.unwrap_or_default();
        Ok(
            serde_json::json!({"selection":selection.map(|v|serde_json::from_str::<Value>(&v)).transpose()?,"effective":effective.map(|v|serde_json::from_str::<Value>(&v)).transpose()?}),
        )
    }
    pub fn model_selection(&self, id: &str, value: &Value) -> Result<()> {
        self.lock()?.execute("INSERT INTO session_model(session_id,selection) VALUES(?1,?2) ON CONFLICT(session_id) DO UPDATE SET selection=excluded.selection",params![id,value.to_string()])?;
        Ok(())
    }
    pub fn model_effective(&self, id: &str, value: &Value) -> Result<()> {
        self.lock()?.execute("INSERT INTO session_model(session_id,effective) VALUES(?1,?2) ON CONFLICT(session_id) DO UPDATE SET effective=excluded.effective",params![id,value.to_string()])?;
        Ok(())
    }

    /// Metadata and its UUID receipt commit together before replying to Codex.
    /// A retried call returns its original result, never overwrites newer context.
    pub fn context_tool(&self, id: &str, thread: &str, request: &Value) -> Result<Value> {
        use crate::session_context::{self, UserVisibleContext};
        let mut session = self.get(id)?;
        anyhow::ensure!(
            request["threadId"] == thread && session.thread_id.as_deref() == Some(thread),
            "tool call does not belong to this session"
        );
        let call_id = request["callId"]
            .as_str()
            .filter(|s| !s.is_empty())
            .context("missing tool call ID")?;
        let request_text = request.to_string();
        let mut db = self.lock()?;
        let tx = db.transaction()?;
        let previous: Option<(String, String)> = tx.query_row("SELECT request,response FROM context_tool_receipts WHERE session_id=?1 AND thread_id=?2 AND call_id=?3", params![id,thread,call_id], |r| Ok((r.get(0)?,r.get(1)?))).optional()?;
        if let Some((original, response)) = previous {
            anyhow::ensure!(
                original == request_text,
                "tool call ID reused with different arguments"
            );
            return Ok(serde_json::from_str(&response)?);
        }
        // Read display fields under the same transaction that writes them, so
        // concurrent identity/context updates cannot overwrite each other.
        let (title, presentation): (String, String) = tx.query_row(
            "SELECT sessions.name,session_presentation.value FROM sessions JOIN session_presentation ON sessions.id=session_presentation.session_id WHERE sessions.id=?1",
            [id], |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        session.name = title;
        session.presentation = serde_json::from_str(&presentation)?;
        let result = (|| -> Result<Value> {
            anyhow::ensure!(
                session.presentation.context_reporting,
                "Demodex context tools were not registered for this thread"
            );
            anyhow::ensure!(
                request["namespace"] == "demodex",
                "unsupported tool namespace"
            );
            match request["tool"].as_str().unwrap_or("") {
                "set_user_visible_session_context" => {
                    let mut context: UserVisibleContext =
                        serde_json::from_value(request["arguments"].clone())?;
                    session_context::validate(&mut context, &session.targets)?;
                    session.presentation.context = Some(context);
                    Ok(serde_json::to_value(&session.presentation)?)
                }
                "bug_report" => {
                    let input = serde_json::from_value(request["arguments"].clone())?;
                    crate::bug_reports::record(&tx, &session, input)
                }
                "emergency_call" => {
                    let input = serde_json::from_value(request["arguments"].clone())?;
                    crate::notifications::record_emergency(&tx, &session, input)
                }
                "notify" => {
                    let input: crate::notifications::NotificationInput = serde_json::from_value(request["arguments"].clone())?;
                    crate::notifications::record(&tx, &session, input)
                }
                "set_session_identity" => {
                    let mut update: session_context::IdentityUpdate =
                        serde_json::from_value(request["arguments"].clone())?;
                    update.validate()?;
                    if let Some(title) = update.title { session.name = title; }
                    if let Some(name) = update.name { session.presentation.name = name; }
                    if let Some(icon) = update.icon { session.presentation.icon = icon; }
                    Ok(serde_json::json!({"session_id":session.id,"title":session.name,"presentation":session.presentation}))
                }
                "get_session_context" => {
                    anyhow::ensure!(
                        request["arguments"]
                            .as_object()
                            .is_some_and(|v| v.is_empty()),
                        "get_session_context takes no arguments"
                    );
                    Ok(
                        serde_json::json!({"session_id":session.id,"thread_id":session.thread_id,"title":session.name,"presentation":session.presentation,"environments":session.targets.iter().map(|t| serde_json::json!({"environment_id":t.id,"execution_directory":t.cwd,"executor_guidance":if t.id.starts_with("ssh-"){Some(crate::ssh::AGENT_INSTRUCTIONS)}else{None}})).collect::<Vec<_>>()}),
                    )
                }
                _ => anyhow::bail!("unsupported Demodex tool"),
            }
        })();
        let response = session_context::response(result);
        tx.execute(
            "INSERT INTO context_tool_receipts VALUES(?1,?2,?3,?4,?5,?6)",
            params![
                uuid::Uuid::new_v4().to_string(),
                id,
                thread,
                call_id,
                request_text,
                response.to_string()
            ],
        )?;
        if response["success"] == true && matches!(request["tool"].as_str(), Some("set_user_visible_session_context" | "set_session_identity")) {
            if request["tool"] == "set_session_identity" {
                tx.execute("UPDATE sessions SET name=?2 WHERE id=?1", params![id, session.name])?;
            }
            tx.execute(
                "UPDATE session_presentation SET value=?2 WHERE session_id=?1",
                params![id, serde_json::to_string(&session.presentation)?],
            )?;
        }
        tx.commit()?;
        Ok(response)
    }

    pub fn thread(&self, id: &str, thread: &str) -> Result<()> {
        self.lock()?.execute(
            "UPDATE sessions SET thread_id=?2 WHERE id=?1",
            params![id, thread],
        )?;
        Ok(())
    }

    pub fn status(&self, id: &str, status: &str, error: Option<&str>) -> Result<()> {
        self.lock()?.execute(
            "UPDATE sessions SET status=?2,error=?3 WHERE id=?1",
            params![id, status, error],
        )?;
        Ok(())
    }

    #[cfg(test)]
    pub fn claim_message_files(&self, id: &str, item: &str, targets: &[Target], files: &[demodex_protocol::MessageFile]) -> Result<bool> {
        let db = self.lock()?;
        Ok(db.execute("INSERT OR IGNORE INTO message_files VALUES(?1,?2,?3,?4)", params![id,item,serde_json::to_string(targets)?,serde_json::to_string(files)?])? == 1)
    }
    pub fn completed_message_files(&self, id: &str, item: &str, targets: &[Target], files: &[demodex_protocol::MessageFile], message: &Value) -> Result<bool> {
        let mut db = self.lock()?;
        let tx = db.transaction()?;
        tx.execute("INSERT INTO events(session_id,message) VALUES(?1,?2)", params![id,serde_json::to_string(message)?])?;
        let claimed = tx.execute("INSERT OR IGNORE INTO message_files VALUES(?1,?2,?3,?4)", params![id,item,serde_json::to_string(targets)?,serde_json::to_string(files)?])? == 1;
        tx.commit()?;
        Ok(claimed)
    }
    /// Only orchestration may establish provenance; never infer it from display IDs.
    pub fn record_file_executor(&self, executor: &Target, target: &str) -> Result<()> {
        self.lock()?.execute("INSERT OR IGNORE INTO file_executor_hosts VALUES(?1,?2,?3)", params![executor.id,executor.url,target])?;
        anyhow::ensure!(self.file_executor_host(executor)?.as_deref() == Some(target), "Executor identity already belongs to another file host");
        Ok(())
    }
    pub fn file_executor_host(&self, executor: &Target) -> Result<Option<String>> {
        Ok(self.lock()?.query_row("SELECT target FROM file_executor_hosts WHERE executor=?1 AND endpoint=?2", params![executor.id,executor.url], |r|r.get(0)).optional()?)
    }

    pub fn message_files(&self, id: &str, item: &str) -> Result<Option<(Vec<Target>, Vec<demodex_protocol::MessageFile>)>> {
        let db = self.lock()?;
        let row: Option<(String,String)> = db.query_row("SELECT targets,files FROM message_files WHERE session_id=?1 AND item_id=?2", params![id,item], |r| Ok((r.get(0)?,r.get(1)?))).optional()?;
        row.map(|(targets,files)| Ok((serde_json::from_str(&targets)?,serde_json::from_str(&files)?))).transpose()
    }
    pub fn bind_message_file_host(&self, id: &str, item: &str, file: &demodex_protocol::MessageFile, executor: &str) -> Result<()> {
        let mut db = self.lock()?;
        let tx = db.transaction()?;
        let raw: String = tx.query_row("SELECT files FROM message_files WHERE session_id=?1 AND item_id=?2", params![id,item], |r|r.get(0))?;
        let mut files: Vec<demodex_protocol::MessageFile> = serde_json::from_str(&raw)?;
        let saved = files.iter_mut().find(|f|f.destination == file.destination).and_then(|f|f.checks.iter_mut().find(|c|c.executor == executor)).context("No recorded file executor")?;
        anyhow::ensure!(saved.host.is_none(), "File host was already paired; refusing to replace its identity");
        *saved = file.checks.iter().find(|c|c.executor == executor).context("Missing new file check")?.clone();
        tx.execute("UPDATE message_files SET files=?3 WHERE session_id=?1 AND item_id=?2", params![id,item,serde_json::to_string(&files)?])?;
        let message=serde_json::json!({"method":"demodex/messageFiles","params":{"itemId":item,"files":files}});
        tx.execute("INSERT INTO events(session_id,message) VALUES(?1,?2)", params![id,serde_json::to_string(&message)?])?;
        tx.commit()?;
        Ok(())
    }

    pub fn refresh_message_file(&self, id: &str, item: &str, file: &demodex_protocol::MessageFile) -> Result<()> {
        let mut db = self.lock()?;
        let tx = db.transaction()?;
        let raw: String = tx.query_row("SELECT files FROM message_files WHERE session_id=?1 AND item_id=?2", params![id,item], |r| r.get(0))?;
        let mut files: Vec<demodex_protocol::MessageFile> = serde_json::from_str(&raw)?;
        let saved = files.iter_mut().find(|f| f.destination == file.destination).context("No recorded file link")?;
        for old in &saved.checks {
            if old.host.is_some() {
                anyhow::ensure!(file.checks.iter().find(|c|c.executor == old.executor).is_some_and(|c|c.host == old.host), "File host changed during refresh; refresh again explicitly");
            }
        }
        *saved = file.clone();
        tx.execute("UPDATE message_files SET files=?3 WHERE session_id=?1 AND item_id=?2", params![id,item,serde_json::to_string(&files)?])?;
        let message=serde_json::json!({"method":"demodex/messageFiles","params":{"itemId":item,"files":files}});
        tx.execute("INSERT INTO events(session_id,message) VALUES(?1,?2)", params![id,serde_json::to_string(&message)?])?;
        tx.commit()?;
        Ok(())
    }

    pub fn finish_message_files(&self, id: &str, item: &str, files: &[demodex_protocol::MessageFile]) -> Result<()> {
        let mut db = self.lock()?;
        let tx = db.transaction()?;
        tx.execute("UPDATE message_files SET files=?3 WHERE session_id=?1 AND item_id=?2", params![id,item,serde_json::to_string(files)?])?;
        let message=serde_json::json!({"method":"demodex/messageFiles","params":{"itemId":item,"files":files}});
        tx.execute("INSERT INTO events(session_id,message) VALUES(?1,?2)", params![id,serde_json::to_string(&message)?])?;
        tx.commit()?;
        Ok(())
    }

    pub fn event(&self, id: &str, message: &Value) -> Result<i64> {
        let db = self.lock()?;
        db.execute(
            "INSERT INTO events(session_id,message) VALUES(?1,?2)",
            params![id, serde_json::to_string(message)?],
        )?;
        Ok(db.last_insert_rowid())
    }

    pub(crate) fn event_batch(&self, id: &str, messages: &[&Value]) -> Result<()> {
        if messages.is_empty() { return Ok(()); }
        let encoded = messages.iter().map(serde_json::to_string)
            .collect::<serde_json::Result<Vec<_>>>()?;
        let mut db = self.lock()?;
        let tx = db.transaction()?;
        {
            let mut insert = tx.prepare_cached("INSERT INTO events(session_id,message) VALUES(?1,?2)")?;
            for message in encoded { insert.execute(params![id, message])?; }
        }
        tx.commit()?;
        Ok(())
    }

    #[cfg(test)]
    pub fn conversation(&self, id: &str) -> Result<demodex_protocol::ConversationSnapshot> {
        self.conversation_page(id, None)
    }

    pub fn conversation_page(&self, id: &str, older: Option<&demodex_protocol::ConversationPageCursor>) -> Result<demodex_protocol::ConversationSnapshot> {
        self.conversation_page_bytes(id, older, CONVERSATION_PAGE_BYTES)
    }

    pub(crate) fn conversation_search_page(&self, id: &str, older: Option<&demodex_protocol::ConversationPageCursor>) -> Result<demodex_protocol::ConversationSnapshot> {
        // Search returns only a match and cursor, so it need not pay browser
        // rendering/transfer costs or use the smaller interactive page limit.
        self.indexed_conversation_page(id, older, 10 * 1024 * 1024, usize::MAX)
    }

    fn conversation_page_bytes(&self, id: &str, older: Option<&demodex_protocol::ConversationPageCursor>, budget: usize) -> Result<demodex_protocol::ConversationSnapshot> {
        self.indexed_conversation_page(id, older, budget, CONVERSATION_PAGE_ITEMS)
    }

    fn replayed_conversation_page_limits(&self, id: &str, older: Option<&demodex_protocol::ConversationPageCursor>, budget: usize, item_limit: usize) -> Result<demodex_protocol::ConversationSnapshot> {
        let end: i64 = self.lock()?.query_row("SELECT COALESCE(MAX(seq),0) FROM events WHERE session_id=?1", [id], |r| r.get(0))?;
        let through = older.map_or(end, |cursor| cursor.through);
        ensure!((0..=end).contains(&through), "Invalid conversation cursor");
        // Serialize projection builds separately from the database lock. State
        // reads and event ingestion remain available while history is projected.
        let mut cached = self.1.lock().map_err(|_|anyhow::anyhow!("conversation cache poisoned"))?;
        let projection = if let Some(index) = cached.iter().position(|p| p.id == id && p.through == through) {
            let projection = cached.remove(index);
            cached.push(projection.clone());
            projection
        } else {
            // Advance the newest eligible projection. An older page must never
            // inherit events beyond its high-water mark.
            let previous = cached.iter().enumerate().filter(|(_, p)| p.id == id && p.through < through)
                .max_by_key(|(_, p)| p.through).map(|(index, _)| index);
            let (mut transcript, mut count, mut after) = if let Some(index) = previous {
                let previous = cached.remove(index);
                let count = previous.event_count;
                let after = previous.through;
                let items = match Arc::try_unwrap(previous) {
                    Ok(previous) => previous.items,
                    Err(previous) => previous.items.clone(),
                };
                (demodex_protocol::transcript::Transcript::restore_projection(items, after), count, after)
            } else {
                (demodex_protocol::transcript::Transcript::for_projection(), 0, 0)
            };
            while after < through {
                let batch = self.projection_events(id, after, through)?;
                if batch.is_empty() { break; }
                after = batch.last().unwrap().seq;
                count += batch.len() as u64;
                transcript.append_records(batch.iter().map(|event| (Some(event.seq), event.at.as_str(), &event.message)));
            }
            let items = transcript.into_projection();
            let sizes = items.iter().map(|item|serde_json::to_vec(item).map(|bytes|bytes.len() + 1)).collect::<std::result::Result<Vec<_>, _>>()?;
            let projection = Arc::new(ConversationProjection { id:id.into(), through, event_count:count, items, sizes });
            let size = projection.sizes.iter().sum::<usize>();
            if size <= CONVERSATION_CACHE_BYTES {
                while !cached.is_empty() && (cached.len() >= 8 || cached.iter().map(|p| p.sizes.iter().sum::<usize>()).sum::<usize>() + size > CONVERSATION_CACHE_BYTES) {
                    cached.remove(0);
                }
                cached.push(projection.clone());
            }
            projection
        };
        drop(cached);
        let before = older.map_or(projection.items.len() as u64, |cursor|cursor.before);
        ensure!(before <= projection.items.len() as u64, "Invalid conversation item cursor");
        let before = before as usize;
        let mut start = before;
        let mut bytes = 1024usize; // Reserve space for page metadata.
        while start > 0 && before - start < item_limit {
            let size = projection.sizes[start - 1];
            // An indivisible oversized item gets its own page; never truncate it
            // or return an empty page with a cursor that cannot make progress.
            if start < before && bytes.saturating_add(size) > budget { break; }
            bytes = bytes.saturating_add(size);
            start -= 1;
        }
        Ok(demodex_protocol::ConversationSnapshot {
            items:projection.items[start..before].to_vec(), cursor:through,
            event_count:projection.event_count,
            older:(start > 0).then_some(demodex_protocol::ConversationPageCursor { through, before:start as u64 }),
        })
    }

    fn projection_events(&self, id: &str, after: i64, through: i64) -> Result<Vec<Event>> {
        let rows: Vec<(i64, String, String)> = {
            let db = self.lock()?;
            let mut query = db.prepare("SELECT seq,at,message FROM events WHERE session_id=?1 AND seq>?2 AND seq<=?3 ORDER BY seq LIMIT 500")?;
            query.query_map(params![id, after, through], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<_>>()?
        };
        rows.into_iter().map(|(seq, at, encoded)| {
            #[derive(serde::Deserialize)]
            struct Header { #[serde(default)] method: Value }
            let relevant = serde_json::from_str::<Header>(&encoded)
                .map(|header| demodex_protocol::transcript::affects_transcript(header.method.as_str().unwrap_or_default()))
                .unwrap_or(true); // Preserve validation/handling of non-object records.
            let message = if relevant {
                serde_json::from_str(&encoded)?
            } else { Value::Null };
            Ok(Event { seq, at, message })
        }).collect()
    }

    pub fn events(&self, id: &str, after: i64) -> Result<Vec<Event>> {
        let db = self.lock()?;
        let mut query = db.prepare("SELECT seq,at,message FROM events WHERE session_id=?1 AND seq>?2 ORDER BY seq LIMIT 500")?;
        let rows = query.query_map(params![id, after], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get::<_, String>(2)?))
        })?;
        rows.map(|r| {
            let (seq, at, message) = r?;
            Ok(Event {
                seq,
                at,
                message: serde_json::from_str(&message)?,
            })
        })
        .collect()
    }

    pub fn pending(&self, id: &str) -> Result<Vec<Pending>> {
        let db = self.lock()?;
        let mut query = db.prepare("SELECT key,method,params,state FROM pending WHERE session_id=?1 AND state != 'resolved' ORDER BY rowid")?;
        let rows = query.query_map([id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get::<_, String>(2)?, r.get(3)?))
        })?;
        rows.map(|r| {
            let (key, method, p, state) = r?;
            Ok(Pending {
                key,
                method,
                params: serde_json::from_str(&p)?,
                state,
            })
        })
        .collect()
    }

    pub fn request(&self, id: &str, generation: &str, message: &Value) -> Result<()> {
        self.lock()?.execute("INSERT OR IGNORE INTO pending(key,session_id,generation,rpc_id,method,params,state) VALUES(?1,?2,?3,?4,?5,?6,'pending')",
            params![format!("{generation}:{}",message["id"]),id,generation,message["id"].to_string(),message["method"].as_str().unwrap_or("unknown"),message["params"].to_string()])?;
        Ok(())
    }

    pub fn claim(&self, id: &str, key: &str, generation: &str) -> Result<Value> {
        let mut db = self.lock()?;
        let tx = db.transaction()?;
        let rpc_id: String = tx.query_row("SELECT rpc_id FROM pending WHERE key=?1 AND session_id=?2 AND generation=?3 AND state='pending'", params![key,id,generation], |r| r.get(0)).optional()?.context("request is no longer answerable on this connection")?;
        tx.execute("UPDATE pending SET state='responding' WHERE key=?1", [key])?;
        tx.commit()?;
        Ok(serde_json::from_str(&rpc_id)?)
    }

    pub fn request_state(&self, key: &str, state: &str) -> Result<()> {
        self.lock()?.execute(
            "UPDATE pending SET state=?2 WHERE key=?1 AND state NOT IN ('resolved','unavailable')",
            params![key, state],
        )?;
        Ok(())
    }

    pub fn resolve(&self, generation: &str, rpc_id: &Value) -> Result<()> {
        self.lock()?.execute(
            "UPDATE pending SET state='resolved' WHERE generation=?1 AND rpc_id=?2",
            params![generation, rpc_id.to_string()],
        )?;
        Ok(())
    }

    pub fn disconnected(&self, id: &str, generation: &str) -> Result<()> {
        self.lock()?.execute("UPDATE pending SET state='unavailable' WHERE session_id=?1 AND generation=?2 AND state!='resolved'", params![id,generation])?;
        Ok(())
    }
}


impl crate::store::Store {
    pub(crate) fn prompt_record(&self, id: &str) -> Result<Value> {
        let text: Option<String> = self.0.lock().unwrap().query_row("SELECT value FROM prompt_settings WHERE id=?1", [id], |r| r.get(0)).optional()?;
        Ok(text.map(|s| serde_json::from_str(&s)).transpose()?.unwrap_or(Value::Null))
    }
    pub(crate) fn put_prompt_record(&self, id: &str, value: &Value) -> Result<()> {
        self.0.lock().unwrap().execute("INSERT INTO prompt_settings VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET value=excluded.value", params![id, value.to_string()])?;
        Ok(())
    }
    /// New Session form preference; never changes existing session policies.
    pub(crate) fn default_sandbox(&self) -> Result<Option<Sandbox>> {
        serde_json::from_value(self.prompt_record("default_sandbox")?)
            .context("Invalid saved default sandbox")
    }
    pub(crate) fn default_models(&self) -> Result<demodex_protocol::DefaultModels> {
        let record = self.prompt_record("default_models")?;
        if record.is_null() { return Ok(Default::default()); }
        serde_json::from_value(record).context("Invalid saved default models")
    }

    pub(crate) fn set_default_models(&self, settings: &demodex_protocol::DefaultModels) -> Result<()> {
        self.put_prompt_record("default_models", &serde_json::to_value(settings)?)
    }

    pub(crate) fn set_default_sandbox(&self, sandbox: Option<Sandbox>) -> Result<()> {
        self.put_prompt_record("default_sandbox", &serde_json::to_value(sandbox)?)
    }
    pub(crate) fn prompt_settings(&self) -> Result<(u64, demodex_protocol::PromptSettings)> {
        let value = self.prompt_record("server")?;
        Ok((value["revision"].as_u64().unwrap_or(0), if value.is_null() { demodex_protocol::PromptSettings::default() } else { serde_json::from_value(value["settings"].clone())? }))
    }
    pub(crate) fn set_prompt_settings(&self, expected: u64, settings: &demodex_protocol::PromptSettings) -> Result<u64> {
        crate::prompts::validate(settings)?;
        let mut connection = self.0.lock().unwrap();
        let tx = connection.transaction()?;
        let old: Option<String> = tx.query_row("SELECT value FROM prompt_settings WHERE id='server'", [], |r|r.get(0)).optional()?;
        let revision = old.map(|s|serde_json::from_str::<Value>(&s)).transpose()?.and_then(|v|v["revision"].as_u64()).unwrap_or(0);
        ensure!(expected == revision, "Prompt settings changed in another window. Reload before saving.");
        let revision=revision.checked_add(1).context("Prompt revision exhausted")?;
        tx.execute("INSERT INTO prompt_settings VALUES('server',?1) ON CONFLICT(id) DO UPDATE SET value=excluded.value", [json!({"revision":revision,"settings":settings}).to_string()])?;
        tx.commit()?;
        Ok(revision)
    }
}
impl Store { pub(crate) fn remove_legacy_prompt(&self,id:&str)->Result<()> { self.0.lock().unwrap().execute("DELETE FROM session_prompt WHERE session_id=?1",[id])?;Ok(()) } }


#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn default_sandbox_persists_without_changing_sessions_and_rejects_corruption() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("sandbox.db");
        let store = Store::open(&path)?;
        assert_eq!(store.default_sandbox()?, None);
        let session = store.create("Existing", "ws://localhost:1", &[], Some("sandbox"))?;
        store.sandbox(&session.id, Some(Sandbox::ReadOnly))?;
        store.set_default_sandbox(Some(Sandbox::DangerFullAccess))?;
        drop(store);
        let store = Store::open(&path)?;
        assert_eq!(store.default_sandbox()?, Some(Sandbox::DangerFullAccess));
        assert_eq!(store.get(&session.id)?.sandbox, Some(Sandbox::ReadOnly));
        store.set_default_sandbox(None)?;
        assert_eq!(store.default_sandbox()?, None);
        store.put_prompt_record("default_sandbox", &json!("invalid"))?;
        assert!(store.default_sandbox().is_err());
        Ok(())
    }

    #[test]
    fn last_user_message_uses_only_accepted_submissions_and_survives_upgrade() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("messages.db");
        let store = Store::open(&path)?;
        let session = store.create("A", "ws://localhost:1", &[], Some("a"))?;
        assert_eq!(session.last_user_message_at, None);
        // Simulate a database from before the lookup index existed.
        store.lock()?.execute_batch("DROP INDEX events_user_message")?;
        for (method, at) in [
            ("demodex/promptAccepted", "2026-10-01T10:00:00.000Z"),
            ("demodex/promptSteered", "2026-10-01T11:00:00.000Z"),
            ("demodex/promptQueued", "2026-10-01T12:00:00.000Z"),
        ] {
            let seq = store.event(&session.id, &json!({"method":method}))?;
            store.lock()?.execute("UPDATE events SET at=?2 WHERE seq=?1", params![seq,at])?;
            assert_eq!(store.get(&session.id)?.last_user_message_at.as_deref(), Some(at));
        }
        for method in ["item/completed", "demodex/threadSnapshot", "demodex/promptSteering", "demodex/promptSteeringFailed", "turn/started"] {
            store.event(&session.id, &json!({"method":method}))?;
        }
        drop(store);
        let store = Store::open(&path)?;
        assert_eq!(store.get(&session.id)?.last_user_message_at.as_deref(), Some("2026-10-01T12:00:00.000Z"));
        let plan: String = store.lock()?.query_row("EXPLAIN QUERY PLAN SELECT at FROM events WHERE session_id=?1 AND json_extract(message,'$.method') IN ('demodex/promptAccepted','demodex/promptSteered','demodex/promptQueued') ORDER BY seq DESC LIMIT 1", [&session.id], |r|r.get(3))?;
        assert!(plan.contains("events_user_message"), "{plan}");
        Ok(())
    }

    #[test]
    fn stars_and_order_stay_within_groups_and_survive_restart() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("order.db");
        let store = Store::open(&path)?;
        let a = store.create("A","ws://localhost:1",&[],Some("a"))?;
        let b = store.create("B","ws://localhost:1",&[],Some("b"))?;
        let c = store.create("C","ws://localhost:1",&[],Some("c"))?;
        let d = store.create("D","ws://localhost:1",&[Target{id:"host".into(),url:"ws://localhost:2".into(),cwd:"/other".into()}],Some("d"))?;
        assert!(store.move_session(&a.id,&c.id).is_err());
        store.move_session(&b.id,&a.id)?;
        assert_eq!(store.list()?[0].id,b.id);
        store.star(&a.id,true)?;
        assert!(store.move_session(&b.id,&a.id).is_err());
        assert!(store.move_session(&b.id,&d.id).is_err());
        store.star(&c.id,true)?;
        store.move_session(&c.id,&a.id)?;
        assert!(store.get(&c.id)?.sort_order < store.get(&a.id)?.sort_order);
        store.archive(&c.id,true)?;
        assert!(store.move_session(&c.id,&a.id).is_err());
        store.archive(&c.id,false)?;
        drop(store);
        let store = Store::open(&path)?;
        assert!(store.get(&a.id)?.starred);
        assert!(store.get(&c.id)?.starred);
        assert!(!store.get(&b.id)?.starred);
        assert!(store.get(&c.id)?.sort_order < store.get(&a.id)?.sort_order);
        assert_eq!(store.get(&b.id)?.thread_id.as_deref(),Some("b"));
        Ok(())
    }

    #[test]
    fn conversation_snapshot_preserves_projection_cursor_and_raw_events() -> Result<()> {
        let store = Store::open(Path::new(":memory:"))?;
        let id = store.create("history", "ws://localhost:1", &[], None)?.id;
        store.event(&id, &json!({"method":"item/started","params":{"item":{"id":"message","type":"agentMessage","text":""}}}))?;
        for _ in 0..1100 {
            store.event(&id, &json!({"method":"item/agentMessage/delta","params":{"itemId":"message","delta":"x"}}))?;
        }
        store.event(&id, &json!({"method":"future/unknown","params":{"keep":"original"}}))?;
        let snapshot = store.conversation(&id)?;
        assert_eq!(snapshot.event_count, 1102);
        assert_eq!(snapshot.items.len(), 1);
        assert_eq!(snapshot.items[0]["text"].as_str().unwrap().len(), 1100);
        let at = snapshot.items[0]["_demodexAt"].clone();
        assert!(at.is_string());
        let mut restored = demodex_protocol::transcript::Transcript::restore(&snapshot.items, snapshot.cursor);
        assert!(store.events(&id, snapshot.cursor)?.is_empty());
        store.event(&id, &json!({"method":"item/completed","params":{"item":{"id":"message","type":"agentMessage","text":"done"}}}))?;
        restored.append(&store.events(&id, snapshot.cursor)?.into_iter().map(|e|json!(e)).collect::<Vec<_>>());
        let fresh = store.conversation(&id)?;
        assert_eq!(*restored.chunks[0][0], fresh.items[0]);
        assert_eq!(fresh.items[0]["_demodexAt"], at);
        assert_eq!(store.events(&id, snapshot.cursor - 1)?[0].message["method"], "future/unknown");
        Ok(())
    }

    #[test]
    fn conversation_pages_are_stable_complete_and_preserve_live_updates() -> Result<()> {
        let store = Store::open(Path::new(":memory:"))?;
        let id = store.create("paged", "ws://localhost:1", &[], None)?.id;
        for n in 0..8 {
            store.event(&id, &json!({"method":"item/completed","params":{"item":{"id":format!("item-{n}"),"type":"agentMessage","text":"x".repeat(400)}}}))?;
        }
        let first = store.conversation_page_bytes(&id, None, 2300)?;
        assert!(first.older.is_some());
        assert!(serde_json::to_vec(&first)?.len() <= 2300);
        assert_eq!(first.items.last().unwrap()["id"], "item-7");
        let mut view = demodex_protocol::transcript::Transcript::restore(&first.items, first.cursor);
        store.event(&id, &json!({"method":"item/completed","params":{"item":{"id":"item-0","type":"agentMessage","text":"newer completion"}}}))?;
        let fresh = store.conversation_page(&id, None)?; // Evict the old projection.
        view.append(&store.events(&id, first.cursor)?.into_iter().map(|e|json!(e)).collect::<Vec<_>>());
        let live_cursor = view.cursor();
        let mut older = first.older;
        let mut all = first.items;
        while let Some(cursor) = older {
            let page = store.conversation_page_bytes(&id, Some(&cursor), 2300)?;
            assert_eq!(page.cursor, first.cursor);
            assert_eq!(page.event_count, 8);
            assert!(!page.items.is_empty());
            view.prepend(&page.items);
            let mut items = page.items;
            items.extend(all);
            all = items;
            older = page.older;
        }
        assert_eq!(all.len(), 8);
        for (n, item) in all.iter().enumerate() { assert_eq!(item["id"], format!("item-{n}")); }
        assert_eq!(view.cursor(), live_cursor);
        assert_eq!(view.chunks[0][0]["text"], "newer completion");
        assert_eq!(view.chunks.iter().map(|c|c.len()).sum::<usize>(), 8);
        assert_eq!(fresh.items[0]["text"], "newer completion");
        let oversized = store.conversation_page_bytes(&id, None, 1)?;
        assert_eq!(oversized.items.len(), 1);
        assert!(oversized.older.is_some());
        let invalid = demodex_protocol::ConversationPageCursor { through:live_cursor, before:1000 };
        assert!(store.conversation_page(&id, Some(&invalid)).is_err());
        Ok(())
    }

    #[test]
    fn conversation_index_survives_restart_and_preserves_old_cursors() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("state.sqlite");
        let store = Store::open(&path)?;
        let id = store.create("checkpoint", "ws://localhost:1", &[], None)?.id;
        store.event(&id, &json!({"method":"item/started","params":{"turnId":"turn","item":{"id":"live","type":"agentMessage","text":"first"}}}))?;
        let old = store.conversation(&id)?;
        // Cross multiple index batches using events with no display effect.
        let ignored = json!({"method":"future/unknown","params":{"retained":"raw"}});
        store.event_batch(&id, &vec![&ignored; 10_000])?;
        let first = store.conversation(&id)?;
        assert_eq!(first.event_count, 10_001);
        assert_eq!(first.items, old.items);
        assert_eq!(store.lock()?.query_row("SELECT COUNT(*) FROM conversation_index", [], |r| r.get::<_, i64>(0))?, 1);
        drop(store);
        let store = Store::open(&path)?;
        let restored = store.conversation(&id)?;
        assert_eq!(serde_json::to_value(&restored)?, serde_json::to_value(&first)?);
        store.event(&id, &json!({"method":"item/agentMessage/delta","params":{"itemId":"live","delta":" continued"}}))?;
        store.event(&id, &json!({"method":"turn/completed","params":{"turn":{"id":"turn","status":"completed"}}}))?;
        let advanced = store.conversation(&id)?;
        assert_eq!(advanced.items[0]["text"], "first continued");
        assert_eq!(advanced.items[0]["_demodexLifecycle"], "ended");
        assert_eq!(advanced.items[0]["_demodexAt"], first.items[0]["_demodexAt"]);
        let older = store.conversation_page(&id, Some(&demodex_protocol::ConversationPageCursor { through:old.cursor, before:1 }))?;
        assert_eq!(serde_json::to_value(older)?, serde_json::to_value(old)?);
        // A changed projection version rebuilds from authoritative events.
        store.1.lock().unwrap().clear();
        store.lock()?.execute("UPDATE conversation_index SET version=-1", [])?;
        let rebuilt = store.conversation(&id)?;
        assert_eq!(serde_json::to_value(rebuilt)?, serde_json::to_value(advanced)?);
        assert_eq!(store.events(&id, first.cursor - 1)?[0].message, ignored);
        Ok(())
    }

    #[test]
    fn conversation_pages_bound_small_items_and_cache_multiple_sessions() -> Result<()> {
        let store = Store::open(Path::new(":memory:"))?;
        let a = store.create("a", "ws://localhost:1", &[], None)?.id;
        let b = store.create("b", "ws://localhost:1", &[], None)?.id;
        for n in 0..CONVERSATION_PAGE_ITEMS + 1 {
            store.event(&a, &json!({"method":"item/completed","params":{"item":{"id":format!("item-{n}"),"type":"agentMessage","text":"short"}}}))?;
        }
        let page = store.conversation(&a)?;
        assert_eq!(page.items.len(), CONVERSATION_PAGE_ITEMS);
        let older = store.conversation_page(&a, page.older.as_ref())?;
        assert_eq!(older.items.len(), 1);
        assert_eq!(older.items[0]["id"], "item-0");
        assert!(older.older.is_none());
        store.conversation(&b)?;
        assert!(store.1.lock().unwrap().is_empty());
        assert_eq!(store.lock()?.query_row("SELECT COUNT(*) FROM conversation_index", [], |r| r.get::<_, i64>(0))?, 2);
        assert_eq!(serde_json::to_value(store.conversation(&a)?)?, serde_json::to_value(page)?);
        Ok(())
    }

    #[test]
    fn event_batch_rolls_back_all_fragments_on_insert_failure() -> Result<()> {
        let store = Store::open(Path::new(":memory:"))?;
        let id = store.create("batch", "ws://localhost:1", &[], None)?.id;
        store.lock()?.execute_batch("CREATE TRIGGER reject_fragment BEFORE INSERT ON events WHEN json_extract(NEW.message,'$.params.delta')='fail' BEGIN SELECT RAISE(ABORT,'test failure'); END;")?;
        let first = json!({"method":"item/agentMessage/delta","params":{"delta":"first"}});
        let fail = json!({"method":"item/agentMessage/delta","params":{"delta":"fail"}});
        assert!(store.event_batch(&id, &[&first, &fail]).is_err());
        assert!(store.events(&id, 0)?.is_empty());
        store.event_batch(&id, &[&first])?;
        assert_eq!(store.events(&id, 0)?[0].message, first);
        Ok(())
    }

    #[test]
    fn ordering_separates_targets_at_the_same_path() -> Result<()> {
        let store = Store::open(Path::new(":memory:"))?;
        let host = Target { id:"host-old".into(), url:"ws://localhost:1".into(), cwd:"/project".into() };
        let a = store.create("host", "ws://localhost:1", std::slice::from_ref(&host), None)?;
        let mut other = host.clone(); other.id = "ssh-other".into();
        let b = store.create("ssh", "ws://localhost:1", &[other], None)?;
        let mut host = host; host.id = "host-new".into();
        let c = store.create("host again", "ws://localhost:1", &[host], None)?;
        assert_eq!(session_group(&a), session_group(&c));
        assert_ne!(session_group(&a), session_group(&b));
        store.reorder_sessions(&[a.id.clone(),c.id.clone()], &[c.id,a.id])?;
        Ok(())
    }

    #[test]
    fn atomic_reorder_rejects_stale_partial_and_cross_group_lists() -> Result<()> {
        let store = Store::open(std::path::Path::new(":memory:"))?;
        let a=store.create("A","ws://localhost:1",&[],Some("a"))?.id;
        let b=store.create("B","ws://localhost:1",&[],Some("b"))?.id;
        let c=store.create("C","ws://localhost:1",&[],Some("c"))?.id;
        let original=vec![a.clone(),b.clone(),c.clone()];
        let reordered=vec![c.clone(),a.clone(),b.clone()];
        store.reorder_sessions(&original,&reordered)?;
        assert_eq!(store.list()?.iter().map(|s|s.id.clone()).collect::<Vec<_>>(),reordered);
        assert!(store.reorder_sessions(&original,&reordered).is_err());
        assert!(store.reorder_sessions(&reordered,&[a.clone(),a.clone(),b.clone()]).is_err());
        assert!(store.reorder_sessions(&[a.clone(),b.clone()],&[b.clone(),a.clone()]).is_err());
        store.star(&a,true)?;
        assert!(store.reorder_sessions(&reordered,&original).is_err());
        store.reorder_sessions(&[c.clone(),b.clone()],&[b.clone(),c.clone()])?;
        store.archive(&c,true)?;
        assert!(store.reorder_sessions(&[b.clone(),c.clone()],&[c,b]).is_err());
        Ok(())
    }

    #[test]
    fn rename_validates_and_preserves_identity_across_restart() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("rename.db");
        let id;
        {
            let store = Store::open(&path)?;
            let session = store.create("Before", "ws://localhost:1", &[], Some("thread"))?;
            id = session.id;
            assert!(store.rename(&id, "   ").is_err());
            assert!(store.rename(&id, &"a".repeat(121)).is_err());
            store.rename(&id, "  After 🦆  ")?;
        }
        let session = Store::open(&path)?.get(&id)?;
        assert_eq!(session.name,"After 🦆");
        assert_eq!(session.thread_id.as_deref(),Some("thread"));
        Ok(())
    }

    #[tokio::test]
    async fn archive_requires_stopped_state_and_survives_restart_without_losing_history()
    -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("archive.db");
        let id;
        {
            let manager = crate::manager::Manager::new(Store::open(&path)?);
            let session = manager
                .store
                .create("keep", "ws://localhost:1", &[], Some("thread"))?;
            id = session.id;
            manager.store.event(&id, &json!({"history":"preserved"}))?;
            for state in [
                "working",
                "active",
                "waiting",
                "connecting",
                "running",
                "error",
            ] {
                manager.store.status(&id, state, None)?;
                assert!(manager.archive(&id, true).await.is_err());
                assert!(!manager.store.get(&id)?.archived);
            }
            manager.store.status(&id, "disconnected", None)?;
            manager.archive(&id, true).await?;
            assert!(
                manager
                    .prompt(&id, "must not run")
                    .await
                    .unwrap_err()
                    .to_string()
                    .contains("Restore")
            );
            assert!(
                manager
                    .connect(&id)
                    .await
                    .unwrap_err()
                    .to_string()
                    .contains("Restore")
            );
        }
        let manager = crate::manager::Manager::new(Store::open(&path)?);
        assert!(manager.store.get(&id)?.archived);
        assert_eq!(manager.store.get(&id)?.thread_id.as_deref(), Some("thread"));
        assert_eq!(manager.store.events(&id, 0)?.len(), 1);
        manager.archive(&id, false).await?;
        assert!(!manager.store.get(&id)?.archived);
        assert!(manager.archive("missing", true).await.is_err());
        Ok(())
    }

    #[test]
    fn approval_cannot_be_answered_twice_or_on_replacement_connection() -> Result<()> {
        let store = Store::open(Path::new(":memory:"))?;
        let session = store.create("test", "ws://localhost:1", &[], None)?;
        store.request(
            &session.id,
            "first",
            &json!({"id":7,"method":"approval","params":{}}),
        )?;
        assert!(store.claim(&session.id, "first:7", "replacement").is_err());
        assert_eq!(store.claim(&session.id, "first:7", "first")?, json!(7));
        assert!(store.claim(&session.id, "first:7", "first").is_err());
        Ok(())
    }
    #[test]
    fn late_send_acknowledgement_cannot_revive_a_lost_approval() -> Result<()> {
        let store = Store::open(Path::new(":memory:"))?;
        let session = store.create("test", "ws://localhost:1", &[], None)?;
        store.request(
            &session.id,
            "old",
            &json!({"id":7,"method":"approval","params":{}}),
        )?;
        store.claim(&session.id, "old:7", "old")?;
        store.disconnected(&session.id, "old")?;
        store.request_state("old:7", "delivered")?;
        assert_eq!(store.pending(&session.id)?[0].state, "unavailable");
        assert!(store.claim(&session.id, "old:7", "replacement").is_err());
        Ok(())
    }

    #[test]
    fn restart_keeps_identity_and_history_but_not_live_approvals() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("state.db");
        let id;
        {
            let store = Store::open(&path)?;
            let s = store.create("test", "ws://localhost:1", &[], None)?;
            id = s.id;
            store.thread(&id, "thread-original")?;
            store.event(&id, &json!({"hello":"world"}))?;
            store.request(&id, "old", &json!({"id":1,"method":"approval","params":{}}))?;
        }
        let store = Store::open(&path)?;
        assert_eq!(
            store.get(&id)?.thread_id.as_deref(),
            Some("thread-original")
        );
        assert_eq!(store.events(&id, 0)?.len(), 1);
        assert_eq!(store.pending(&id)?[0].state, "unavailable");
        assert!(store.claim(&id, "old:1", "old").is_err());
        Ok(())
    }
}
