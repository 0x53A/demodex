use super::*;
use crate::{manager::Manager, store::Store};
use std::os::unix::fs::OpenOptionsExt;
use tokio::process::Command;

fn write_secret(path: &std::path::Path, value: &str) -> Result<()> {
    use std::io::Write;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?
        .write_all(value.as_bytes())?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires a Tuwunel v2.1.0 binary in DEMODEX_TEST_TUWUNEL"]
async fn real_homeserver_shared_rooms() -> Result<()> {
    let binary = std::env::var("DEMODEX_TEST_TUWUNEL")?;
    let root = tempfile::tempdir()?;
    let socket = root.path().join("matrix.sock");
    let server = "matrix.test";
    let config_file = root.path().join("tuwunel.toml");
    let registrations = root.path().join("appservices");
    std::fs::create_dir(&registrations)?;
    let appservice_token = "test-appservice-token";
    let password = "test-human-password";
    std::fs::write(
        registrations.join("demodex.yaml"),
        format!(
            r#"
id: demodex
url: null
as_token: {appservice_token}
hs_token: test-homeserver-token
sender_localpart: demodex
rate_limited: false
namespaces:
  users:
    - exclusive: true
      regex: '^@demodex_[0-9a-f]{{32}}:matrix\.test$'
  aliases:
    - exclusive: true
      regex: '^#demodex_[0-9a-f]{{32}}:matrix\.test$'
  rooms: []
"#
        ),
    )?;
    std::fs::write(
        &config_file,
        format!(
            r#"
[global]
server_name = "{server}"
database_path = "{}"
appservice_dir = "{}"
[global.http.listen]
unix_socket_path = "{}"
[global.federation]
enable = false
[global.encryption]
allow = false
"#,
            root.path().join("db").display(),
            registrations.display(),
            socket.display()
        ),
    )?;
    let log_path = root.path().join("tuwunel.log");
    let log = std::fs::File::create(&log_path)?;
    let mut child = Command::new(binary)
        .arg("--config")
        .arg(config_file)
        .args(["--execute", &format!("users create_user lukas {password}")])
        .stdout(log.try_clone()?)
        .stderr(log)
        .kill_on_drop(true)
        .spawn()?;
    let result = async {
        let client = reqwest::Client::builder().no_proxy().unix_socket(socket.clone()).timeout(Duration::from_secs(2)).build()?;
        let deadline = Instant::now() + Duration::from_secs(15);
        let token = loop {
            let login = client.post("http://localhost/_matrix/client/v3/login")
                .header("Content-Type","application/json")
                .body(json!({"type":"m.login.password","identifier":{"type":"m.id.user","user":"lukas"},"password":password}).to_string())
                .send().await;
            if let Ok(login) = login && login.status().is_success() {
                let body: Value = serde_json::from_slice(&login.bytes().await?)?;
                break body["access_token"].as_str().context("missing human token")?.to_owned();
            }
            ensure!(Instant::now() < deadline && child.try_wait()?.is_none(), "test homeserver or login did not become ready");
            tokio::time::sleep(Duration::from_millis(300)).await;
        };
        let appservice_token_file = root.path().join("appservice-token");
        let human_token_file = root.path().join("human-token");
        write_secret(&appservice_token_file, appservice_token)?;
        write_secret(&human_token_file, &token)?;
        let matrix_config = || Config {
            socket: Some(socket.clone()), homeserver: None, server_name: server.into(), human_user: format!("@lukas:{server}"),
            appservice_token_file: appservice_token_file.clone(), human_token_file: human_token_file.clone(),
        };
        let db_path = root.path().join("demodex.sqlite");
        let manager = Manager::new(Store::open(&db_path)?);
        assert!(manager.matrix.set(Matrix::new(matrix_config())?).is_ok());
        let matrix = manager.matrix.get().unwrap();
        let db = &manager.store;
        let gpt = db.create("GPT", "ws://localhost:1", &[], None)?.id;
        let claude = db.create("Claude", "ws://localhost:1", &[], None)?.id;
        let gemini = db.create("Gemini", "ws://localhost:1", &[], None)?.id;
        let room = matrix.call(db, &gpt, "matrix_create_room", json!({"room":"spec"}), "create-spec").await?;
        let room_id = room["room_id"].as_str().unwrap();
        // Simulate interruption after Matrix creates the room but before publication.
        db.lock()?.execute("UPDATE matrix_rooms SET room_id = NULL WHERE name = 'spec'", [])?;
        assert_eq!(matrix.call(db, &gpt, "matrix_create_room", json!({"room":"spec"}), "recover-spec").await?, room);
        let watch = matrix.call(db, &claude, "matrix_create_room", json!({"room":"watch"}), "create-watch").await?;
        assert_ne!(room["room_id"], watch["room_id"]);
        assert_eq!(matrix.call(db, &claude, "matrix_create_room", json!({"room":"spec"}), "duplicate").await?, room);
        assert_eq!(matrix.call(db, &gemini, "matrix_list_rooms", json!({}), "").await?["rooms"].as_array().unwrap().len(), 2);

        // Simulate interruption after inviting a session's user but before it joined.
        let late = db.create("Late", "ws://localhost:1", &[], None)?.id;
        let late_local = format!("demodex_{}", uuid::Uuid::parse_str(&late)?.simple());
        let late_user = format!("@{late_local}:{server}");
        matrix.send(&["register"], None, json!({
            "type":"m.login.application_service", "username":late_local, "inhibit_login":true
        })).await?;
        matrix.send(&["rooms", room_id, "invite"], None, json!({"user_id":late_user})).await?;
        assert_eq!(matrix.membership(room_id, &late_user).await?.as_deref(), Some("invite"));
        assert_eq!(matrix.call(db, &late, "matrix_history", json!({"room":"watch"}), "").await?["messages"], json!([]));
        matrix.call(db, &late, "matrix_history", json!({"room":"spec"}), "").await?;
        assert!(matrix.is_joined(room_id, &late_user).await?);

        // Exercise the same private bridge used by the Antigravity VM connection.
        let bridge = Bridge::start(manager.clone(), gemini.clone())?;
        let forward = bridge.forward();
        let (_, socket) = forward.split_once(':').unwrap();
        let guest = reqwest::Client::builder().unix_socket(PathBuf::from(socket)).build()?;
        let response = guest.post("http://localhost/matrix_post")
            .body(json!({"room":"spec","text":"gemini says **hello**"}).to_string()).send().await?.error_for_status()?;
        let from_guest: Value = serde_json::from_slice(&response.bytes().await?)?;
        let gpt_args = json!({"room":"spec","text":"gpt says **hello**"});
        let gpt_post = matrix.call(db, &gpt, "matrix_post", gpt_args.clone(), "gpt-post").await?;
        let duplicate = matrix.call(db, &gpt, "matrix_post", gpt_args, "gpt-post").await?;
        assert_eq!(duplicate["event_id"], gpt_post["event_id"]);
        assert_ne!(from_guest["sender"], gpt_post["sender"]);

        for (sent, speaker) in [(&from_guest, "gemini"), (&gpt_post, "gpt")] {
            let event_id = sent["event_id"].as_str().context("missing sent event ID")?;
            let event = matrix.request(Method::GET,
                &["rooms", room_id, "event", event_id], None, true, &[], None).await?;
            assert_eq!(event["content"]["format"], "org.matrix.custom.html");
            assert_eq!(event["content"]["formatted_body"],
                format!("<p>{speaker} says <strong>hello</strong></p>\n"));
        }

        let history = matrix.call(db, &claude, "matrix_history", json!({"room":"spec"}), "").await?;
        let messages = history["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0]["text"], "gemini says **hello**");
        assert_eq!(messages[1]["text"], "gpt says **hello**");

        let put_human = |room_id: String, tx: String, text: String| async move {
            matrix.request(Method::PUT, &["rooms", &room_id, "send", "m.room.message", &tx],
                None, true, &[], Some(json!({"msgtype":"m.text","body":text}))).await
        };
        put_human(room_id.into(), "human1".into(), "human between calls".into()).await?;
        let between = matrix.call(db, &claude, "matrix_wait",
            json!({"room":"spec","cursor":history["cursor"],"timeout_secs":3,"contains":"between"}), "").await?;
        assert_eq!(between["messages"][0]["text"], "human between calls");
        assert_eq!(between["messages"][0]["sender"], matrix.human_user);

        let wait = async {
            matrix.call(db, &claude, "matrix_wait",
                json!({"room":"spec","cursor":between["cursor"],"timeout_secs":3600,"sender":matrix.human_user}), "").await
        };
        let publish = async {
            tokio::time::sleep(Duration::from_millis(1000)).await;
            put_human(room_id.into(), "human2".into(), "human while waiting".into()).await
        };
        let cli_wait = async {
            let output = Command::new("bash")
                .args(["-c", super::guest::SCRIPT, "demodex-matrix", "wait"])
                .arg(json!({"room":"spec","cursor":between["cursor"],"timeout_secs":3600}).to_string())
                .env("DEMODEX_MATRIX_SOCKET", socket)
                .kill_on_drop(true)
                .output()
                .await?;
            ensure!(output.status.success(), "guest wait: {}", String::from_utf8_lossy(&output.stderr));
            Ok::<Value, anyhow::Error>(serde_json::from_slice(&output.stdout)?)
        };
        let (after, cli_after, _) = tokio::time::timeout(Duration::from_secs(8), async {
            tokio::try_join!(wait, cli_wait, publish)
        }).await??;
        assert_eq!(after["messages"][0]["text"], "human while waiting");
        assert_eq!(cli_after["messages"], after["messages"]);

        let watch_id = watch["room_id"].as_str().unwrap();
        let empty = matrix.call(db, &gemini, "matrix_history", json!({"room":"watch"}), "").await?;
        assert_eq!(empty["messages"], json!([]));
        put_human(watch_id.into(), "human3".into(), "watch only".into()).await?;
        let timed = matrix.call(db, &claude, "matrix_wait",
            json!({"room":"spec","cursor":after["cursor"],"timeout_secs":1}), "").await?;
        assert_eq!(timed["timed_out"], true);
        assert_eq!(timed["messages"], json!([]));
        assert!(matrix.call(db, &claude, "matrix_history",
            json!({"room":"watch","cursor":after["cursor"]}), "").await.is_err());
        let watch_history = matrix.call(db, &gemini, "matrix_wait",
            json!({"room":"watch","cursor":empty["cursor"],"timeout_secs":3}), "").await?;
        assert_eq!(watch_history["messages"][0]["text"], "watch only");
        let human_history = matrix.request(Method::GET, &["rooms",room_id,"messages"], None, true,
            &[("dir","f"), ("filter", r#"{"types":["m.room.message"]}"#)], None).await?;
        assert!(human_history["chunk"].as_array().unwrap().iter().any(|e| e["sender"] == gpt_post["sender"]));

        let large_text = format!("**{}**", "x".repeat(40 * 1024));
        let large_post = guest.post("http://localhost/matrix_post")
            .body(json!({"room":"watch","text":large_text}).to_string())
            .send().await?.error_for_status()?;
        let large_post: Value = serde_json::from_slice(&large_post.bytes().await?)?;
        let event_id = large_post["event_id"].as_str().context("missing large event ID")?;
        let event = matrix.request(Method::GET,
            &["rooms", watch_id, "event", event_id], None, true, &[], None).await?;
        assert_eq!(event["content"]["body"], large_text);
        assert!(event["content"].get("formatted_body").is_none());

        drop(bridge);
        drop(manager);
        let reopened = Store::open(&db_path)?;
        let matrix = Matrix::new(matrix_config())?;
        let posted = matrix.call(&reopened, &gpt, "matrix_post", json!({"room":"spec","text":"after restart"}), "restart").await?;
        assert_eq!(posted["sender"], gpt_post["sender"]);
        let received = matrix.call(&reopened, &claude, "matrix_wait",
            json!({"room":"spec","cursor":timed["cursor"],"timeout_secs":3}), "").await?;
        assert_eq!(received["messages"][0]["text"], "after restart");
        Ok(())
    }.await;
    let _ = child.kill().await;
    result.with_context(|| {
        format!(
            "test homeserver output:\n{}",
            std::fs::read_to_string(log_path).unwrap_or_default()
        )
    })
}
