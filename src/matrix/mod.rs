mod format;
mod guest;
pub(crate) use guest::Bridge;

use crate::store::Store;
use anyhow::{Context, Result, bail, ensure};
use reqwest::{Method, StatusCode, Url};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{path::PathBuf, time::Duration};
use tokio::{sync::Mutex, time::Instant};

const MAX_WAIT: u64 = 3600;
const PAGE_SIZE: usize = 20;
const MAX_WAIT_FILTER_BYTES: usize = 8192;
const MAX_RESPONSE: usize = 2 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub socket: Option<PathBuf>,
    pub homeserver: Option<String>,
    pub server_name: String,
    pub appservice_token_file: PathBuf,
    pub human_user: String,
    pub human_token_file: PathBuf,
}

pub(crate) struct Matrix {
    client: reqwest::Client,
    base: Url,
    server: String,
    appservice_token: String,
    human_user: String,
    human_token: String,
    membership_changes: Mutex<()>,
}

#[derive(Debug)]
struct HomeserverError {
    status: StatusCode,
    code: Option<String>,
}

impl std::fmt::Display for HomeserverError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Matrix homeserver returned {}", self.status)?;
        if let Some(code) = &self.code {
            write!(f, " ({code})")?;
        }
        Ok(())
    }
}

impl std::error::Error for HomeserverError {}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    room_id: String,
    position: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Message {
    event_id: String,
    sender: String,
    text: String,
}

#[derive(Deserialize)]
struct Event {
    #[serde(rename = "type")]
    kind: String,
    event_id: String,
    sender: String,
    content: Value,
}

#[derive(Deserialize)]
struct Page {
    chunk: Vec<Event>,
    end: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RoomName {
    room: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Post {
    room: String,
    text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Read {
    room: String,
    cursor: Option<Cursor>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Wait {
    room: String,
    cursor: Option<Cursor>,
    timeout_secs: u64,
    sender: Option<String>,
    contains: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}

fn valid_room_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 80
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
}

fn token(path: PathBuf) -> Result<String> {
    use std::os::unix::fs::PermissionsExt;
    let file = std::fs::File::open(&path).context("open Matrix token file")?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.permissions().mode() & 0o077 == 0 && metadata.len() <= 8192,
        "Matrix token files must be private regular files (mode 0600 or 0400)"
    );
    let token = std::io::read_to_string(std::io::Read::take(file, 8193))?;
    let token = token.trim();
    ensure!(
        !token.is_empty() && token.len() <= 8192 && token.bytes().all(|b| b.is_ascii_graphic()),
        "invalid Matrix token"
    );
    Ok(token.to_owned())
}

fn errcode(error: &anyhow::Error, expected: &str) -> bool {
    error
        .downcast_ref::<HomeserverError>()
        .and_then(|error| error.code.as_deref())
        == Some(expected)
}

impl Matrix {
    pub(crate) fn new(config: Config) -> Result<Self> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(8));
        let (base, client) = match (config.socket, config.homeserver) {
            (Some(socket), None) => {
                ensure!(socket.is_absolute(), "Matrix socket must be an absolute path");
                (Url::parse("http://localhost/")?, client.unix_socket(socket))
            }
            (None, Some(homeserver)) => {
                let base = Url::parse(&homeserver).context("invalid Matrix homeserver URL")?;
                ensure!(
                    base.scheme() == "http"
                        && base.host_str().is_some_and(|host| {
                            host == "localhost"
                                || host
                                    .trim_matches(['[', ']'])
                                    .parse::<std::net::IpAddr>()
                                    .is_ok_and(|ip| ip.is_loopback())
                        })
                        && base.path() == "/"
                        && base.username().is_empty()
                        && base.password().is_none()
                        && base.query().is_none()
                        && base.fragment().is_none(),
                    "Matrix homeserver must be a loopback HTTP origin"
                );
                (base, client)
            }
            _ => bail!("configure exactly one Matrix socket or loopback homeserver"),
        };
        ensure!(
            !config.server_name.is_empty()
                && config.server_name.len() <= 255
                && config
                    .server_name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':')),
            "invalid Matrix server_name"
        );
        ensure!(
            config.human_user.starts_with('@')
                && config
                    .human_user
                    .split_once(':')
                    .is_some_and(|(local, server)| local.len() > 1
                        && server == config.server_name
                        && local != "@demodex"
                        && !local.starts_with("@demodex_")
                        && !local.chars().any(char::is_whitespace)),
            "human_user must be an ordinary local Matrix user ID"
        );
        Ok(Self {
            client: client.build()?,
            base,
            server: config.server_name,
            appservice_token: token(config.appservice_token_file)?,
            human_user: config.human_user,
            human_token: token(config.human_token_file)?,
            membership_changes: Mutex::new(()),
        })
    }

    async fn request(
        &self,
        method: Method,
        path: &[&str],
        user: Option<&str>,
        human: bool,
        query: &[(&str, &str)],
        body: Option<Value>,
    ) -> Result<Value> {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .map_err(|_| anyhow::anyhow!("invalid Matrix base URL"))?
            .pop_if_empty()
            .extend(["_matrix", "client", "v3"])
            .extend(path);
        if let Some(user) = user {
            url.query_pairs_mut().append_pair("user_id", user);
        }
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query.iter().copied());
        }
        let token = if human {
            &self.human_token
        } else {
            &self.appservice_token
        };
        let request = self.client.request(method, url).bearer_auth(token);
        let request = match body {
            Some(body) => request
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body.to_string()),
            None => request,
        };
        let mut response = request
            .send()
            .await
            .map_err(|error| error.without_url())
            .context("contact Matrix homeserver")?;
        let status = response.status();
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| error.without_url())?
        {
            ensure!(
                body.len() + chunk.len() <= MAX_RESPONSE,
                "Matrix response exceeded its size limit"
            );
            body.extend_from_slice(&chunk);
        }
        if !status.is_success() {
            let code = serde_json::from_slice::<Value>(&body)
                .ok()
                .and_then(|value| {
                    value["errcode"]
                        .as_str()
                        .filter(|code| {
                            code.len() <= 64
                                && code.starts_with("M_")
                                && code.bytes().all(|b| {
                                    b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'
                                })
                        })
                        .map(str::to_owned)
                });
            return Err(HomeserverError { status, code }.into());
        }
        serde_json::from_slice(&body).context("invalid JSON returned by Matrix")
    }

    async fn get(&self, path: &[&str], user: Option<&str>) -> Result<Value> {
        self.request(Method::GET, path, user, false, &[], None)
            .await
    }

    async fn send(&self, path: &[&str], user: Option<&str>, body: Value) -> Result<Value> {
        self.request(Method::POST, path, user, false, &[], Some(body))
            .await
    }

    async fn membership(&self, room_id: &str, user: &str) -> Result<Option<String>> {
        let state = self
            .get(&["rooms", room_id, "state", "m.room.member", user], None)
            .await;
        match state {
            Ok(state) => Ok(state["membership"].as_str().map(str::to_owned)),
            Err(error) if errcode(&error, "M_NOT_FOUND") => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn is_joined(&self, room_id: &str, user: &str) -> Result<bool> {
        Ok(self.membership(room_id, user).await?.as_deref() == Some("join"))
    }

    async fn join(&self, room_id: &str, user: &str, human: bool) -> Result<()> {
        let membership = self.membership(room_id, user).await?;
        if membership.as_deref() == Some("join") {
            return Ok(());
        }
        // An interrupted earlier attempt may have left a pending invitation.
        if membership.as_deref() != Some("invite") {
            self.send(&["rooms", room_id, "invite"], None, json!({"user_id":user}))
                .await?;
        }
        let joined = self
            .request(
                Method::POST,
                &["rooms", room_id, "join"],
                (!human).then_some(user),
                human,
                &[],
                Some(json!({})),
            )
            .await?;
        ensure!(
            joined["room_id"] == room_id,
            "Matrix returned an unexpected joined room"
        );
        Ok(())
    }

    async fn session_user(&self, session_id: &str, room_id: &str) -> Result<String> {
        let uid = uuid::Uuid::parse_str(session_id).context("invalid Demodex session UUID")?;
        let local = format!("demodex_{}", uid.simple());
        let user = format!("@{local}:{}", self.server);
        if self.is_joined(room_id, &user).await? {
            return Ok(user);
        }
        let _guard = self.membership_changes.lock().await;
        if !self.is_joined(room_id, &user).await? {
            match self
                .send(
                    &["register"],
                    None,
                    json!({
                        "type":"m.login.application_service", "username":local, "inhibit_login":true
                    }),
                )
                .await
            {
                Ok(value) => ensure!(
                    value["user_id"] == user,
                    "Matrix returned an unexpected virtual user"
                ),
                Err(error) if errcode(&error, "M_USER_IN_USE") => {}
                Err(error) => return Err(error).context("register session's Matrix user"),
            }
            self.join(room_id, &user, false)
                .await
                .context("join session to Matrix room")?;
        }
        Ok(user)
    }

    fn find_room(&self, store: &Store, name: &str) -> Result<Option<String>> {
        Ok(store.lock()?.query_row(
            "SELECT room_id FROM matrix_rooms WHERE server = ?1 AND name = ?2 AND room_id IS NOT NULL",
            params![self.server, name], |row| row.get(0)
        ).optional()?)
    }

    fn room(&self, store: &Store, name: &str) -> Result<String> {
        self.find_room(store, name)?
            .context("unknown Matrix room; use list_rooms or create_room")
    }

    fn list_rooms(&self, store: &Store) -> Result<Value> {
        let connection = store.lock()?;
        let mut query = connection.prepare(
            "SELECT name,room_id FROM matrix_rooms WHERE server = ?1 AND room_id IS NOT NULL ORDER BY name"
        )?;
        let rooms = query
            .query_map([&self.server], |row| {
                Ok(json!({"room":row.get::<_, String>(0)?, "room_id":row.get::<_, String>(1)?}))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(json!({"rooms":rooms}))
    }

    async fn create_room(&self, store: &Store, name: &str) -> Result<String> {
        ensure!(
            valid_room_name(name),
            "room name must be 1–80 lowercase letters, digits, hyphens or underscores"
        );
        let _guard = self.membership_changes.lock().await;
        if let Some(room_id) = self.find_room(store, name)? {
            return Ok(room_id);
        }
        let whoami = self
            .request(Method::GET, &["account", "whoami"], None, true, &[], None)
            .await?;
        ensure!(
            whoami["user_id"] == self.human_user,
            "the human Matrix token belongs to a different account"
        );

        // Persist an alias before contacting Matrix. An explicit retry can find
        // a room whose creation succeeded after the daemon lost its response.
        let local = {
            let db = store.lock()?;
            db.execute(
                "INSERT OR IGNORE INTO matrix_rooms (server,name,alias) VALUES (?1,?2,?3)",
                params![
                    self.server,
                    name,
                    format!("demodex_{}", uuid::Uuid::new_v4().simple())
                ],
            )?;
            db.query_row(
                "SELECT alias FROM matrix_rooms WHERE server = ?1 AND name = ?2",
                params![self.server, name],
                |row| row.get::<_, String>(0),
            )?
        };
        let alias = format!("#{local}:{}", self.server);
        let resolved = self.get(&["directory", "room", &alias], None).await;
        let room = match resolved {
            Ok(room) => room,
            Err(error) if errcode(&error, "M_NOT_FOUND") => self.send(&["createRoom"], None, json!({
                "name":name, "room_alias_name":local, "visibility":"private", "preset":"private_chat",
                "creation_content":{"m.federate":false},
                "initial_state":[{"type":"m.room.history_visibility","state_key":"","content":{"history_visibility":"shared"}}]
            })).await.context("create Matrix room")?,
            Err(error) => return Err(error).context("look up Matrix room alias"),
        };
        let id = room["room_id"]
            .as_str()
            .filter(|id| id.starts_with('!'))
            .context("Matrix response omitted the room ID")?;
        self.join(id, &self.human_user, true)
            .await
            .context("join the human Matrix account to the room")?;
        store.lock()?.execute(
            "UPDATE matrix_rooms SET room_id = ?1 WHERE server = ?2 AND name = ?3",
            params![id, self.server, name],
        )?;
        Ok(id.to_owned())
    }

    async fn page(
        &self,
        room: &str,
        user: &str,
        cursor: &mut Cursor,
    ) -> Result<(Vec<Message>, bool)> {
        let mut query = vec![("dir", "f"), ("limit", "20")];
        if let Some(position) = &cursor.position {
            query.push(("from", position));
        }
        let page: Page = serde_json::from_value(
            self.request(
                Method::GET,
                &["rooms", room, "messages"],
                Some(user),
                false,
                &query,
                None,
            )
            .await?,
        )
        .context("invalid Matrix room timeline")?;
        ensure!(
            page.chunk.len() <= PAGE_SIZE,
            "Matrix returned too many events"
        );
        let advanced = page.end.is_some() && page.end != cursor.position;
        if advanced {
            cursor.position = page.end;
        }
        let messages = page
            .chunk
            .into_iter()
            .filter_map(|event| {
                if event.kind != "m.room.message" || event.content["msgtype"] != "m.text" {
                    return None;
                }
                let text = event.content["body"].as_str()?;
                Some(Message {
                    event_id: event.event_id,
                    sender: event.sender,
                    text: text.to_owned(),
                })
            })
            .collect();
        Ok((messages, advanced))
    }

    async fn read(
        &self,
        room: &str,
        user: &str,
        cursor: Option<Cursor>,
        wait: Option<&Wait>,
    ) -> Result<Value> {
        let mut cursor = cursor.unwrap_or_else(|| Cursor {
            room_id: room.into(),
            position: None,
        });
        ensure!(
            cursor.room_id == room
                && cursor
                    .position
                    .as_ref()
                    .is_none_or(|position| position.len() <= 4096),
            "cursor must belong to this room and have a valid length"
        );
        let deadline =
            Instant::now() + Duration::from_secs(wait.map_or(8, |wait| wait.timeout_secs));
        loop {
            let page = if wait.is_some() {
                match tokio::time::timeout_at(deadline, self.page(room, user, &mut cursor)).await {
                    Ok(page) => page?,
                    Err(_) => return Ok(json!({"messages":[], "cursor":cursor, "timed_out":true})),
                }
            } else {
                self.page(room, user, &mut cursor).await?
            };
            let (mut messages, advanced) = page;
            if let Some(wait) = wait {
                messages.retain(|message| {
                    wait.sender
                        .as_ref()
                        .is_none_or(|sender| sender == &message.sender)
                        && wait
                            .contains
                            .as_ref()
                            .is_none_or(|needle| message.text.contains(needle))
                });
            }
            if !messages.is_empty() || (wait.is_none() && !advanced) {
                return Ok(json!({"messages":messages, "cursor":cursor, "timed_out":false}));
            }
            if Instant::now() >= deadline {
                if wait.is_some() {
                    return Ok(json!({"messages":[], "cursor":cursor, "timed_out":true}));
                }
                return Ok(json!({"messages":[], "cursor":cursor, "timed_out":false}));
            }
            if !advanced {
                tokio::time::sleep_until(deadline.min(Instant::now() + Duration::from_secs(2)))
                    .await;
            }
        }
    }

    pub(crate) async fn call(
        &self,
        store: &Store,
        session: &str,
        tool: &str,
        args: Value,
        transaction: &str,
    ) -> Result<Value> {
        ensure!(
            !store.get(session)?.archived,
            "archived sessions cannot use Matrix"
        );
        match tool {
            "matrix_list_rooms" => {
                let _: Empty = serde_json::from_value(args)?;
                self.list_rooms(store)
            }
            "matrix_create_room" => {
                let args: RoomName = serde_json::from_value(args)?;
                let room_id = self.create_room(store, &args.room).await?;
                Ok(json!({"room":args.room,"room_id":room_id}))
            }
            "matrix_post" => {
                let args: Post = serde_json::from_value(args)?;
                let content = format::message_content(&args.text)?;
                let room = self.room(store, &args.room)?;
                let user = self.session_user(session, &room).await?;
                let sent = self
                    .request(
                        Method::PUT,
                        &["rooms", &room, "send", "m.room.message", transaction],
                        Some(&user),
                        false,
                        &[],
                        Some(content),
                    )
                    .await?;
                let event_id = sent["event_id"]
                    .as_str()
                    .context("Matrix response omitted the event ID")?;
                Ok(json!({"room_id":room, "event_id":event_id, "sender":user}))
            }
            "matrix_history" => {
                let args: Read = serde_json::from_value(args)?;
                let room = self.room(store, &args.room)?;
                let user = self.session_user(session, &room).await?;
                self.read(&room, &user, args.cursor, None).await
            }
            "matrix_wait" => {
                let mut args: Wait = serde_json::from_value(args)?;
                ensure!(
                    (1..=MAX_WAIT).contains(&args.timeout_secs),
                    "wait timeout must be 1–{MAX_WAIT} seconds"
                );
                ensure!(
                    args.sender
                        .as_ref()
                        .is_none_or(|sender| sender.len() <= 255)
                        && args
                            .contains
                            .as_ref()
                            .is_none_or(|needle| needle.len() <= MAX_WAIT_FILTER_BYTES),
                    "wait filter is too long"
                );
                let room = self.room(store, &args.room)?;
                let user = self.session_user(session, &room).await?;
                self.read(&room, &user, args.cursor.take(), Some(&args))
                    .await
            }
            _ => bail!("unknown Matrix operation"),
        }
    }
}

pub(crate) fn is_tool(name: &str) -> bool {
    matches!(
        name,
        "matrix_list_rooms"
            | "matrix_create_room"
            | "matrix_post"
            | "matrix_history"
            | "matrix_wait"
    )
}

pub(crate) fn tools() -> Vec<Value> {
    let room = json!({"type":"string","description":"A managed room name, as returned by matrix_list_rooms."});
    let cursor = json!({"type":"object","description":"Use the complete cursor returned by history or wait.",
        "properties":{"room_id":{"type":"string"},"position":{"type":["string","null"]}},
        "required":["room_id","position"],"additionalProperties":false});
    [
        ("matrix_list_rooms", "List shared Matrix rooms on this Demodex daemon.", json!({}), json!([])),
        ("matrix_create_room", "Create or open a shared Matrix room. Every Demodex session and the local human account can access it.",
            json!({"room":{"type":"string","pattern":"^[a-z0-9_-]{1,80}$"}}), json!(["room"])),
        ("matrix_post", "Post text with optional Markdown formatting to a shared Matrix room under this session's own identity.",
            json!({"room":room,"text":{"type":"string","maxLength":format::MAX_CONTENT_BYTES,
                "description":"Message text. The JSON-encoded Matrix content may use up to 60 KiB."}}), json!(["room","text"])),
        ("matrix_history", "Read a page of room messages in order, starting at the beginning or the supplied cursor.",
            json!({"room":room,"cursor":cursor}), json!(["room"])),
        ("matrix_wait", "Read from the supplied cursor and wait for matching room messages up to the timeout. Pass the returned cursor to the next call.",
            json!({"room":room,"cursor":cursor,"timeout_secs":{"type":"integer","minimum":1,"maximum":MAX_WAIT},
                "sender":{"type":"string"},"contains":{"type":"string"}}), json!(["room","timeout_secs"])),
    ].into_iter().map(|(name, description, properties, required)| json!({
        "type":"function","name":name,"description":description,
        "inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false}
    })).collect()
}

#[cfg(test)]
mod tests;
