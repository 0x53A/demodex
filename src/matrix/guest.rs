use crate::{manager::Manager, vm_provision::sh};
use anyhow::{Context, Result};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    Method, Request, Response, StatusCode,
    body::{Bytes, Incoming},
};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use std::{convert::Infallible, os::unix::fs::DirBuilderExt, path::PathBuf, sync::Arc};
use tokio::{
    net::UnixListener,
    task::{JoinHandle, JoinSet},
};

pub(super) const SCRIPT: &str = r#"#!/usr/bin/env bash
set -eu
case "${1-}" in
  -h|--help)
    cat <<'HELP'
demodex-matrix list_rooms
demodex-matrix create_room '{"room":"spec-review"}'
demodex-matrix post '{"room":"spec-review","text":"Ready to review."}'
demodex-matrix history '{"room":"spec-review"}'
demodex-matrix wait '{"room":"spec-review","timeout_secs":20}'

Pass the cursor from history or wait as "cursor" to continue reading.
Wait optionally filters by "sender" (Matrix user ID) and "contains" (text).
Set "timeout_secs" to 1–3600. The wait returns early when a message matches.
HELP
    exit 0 ;;
  list_rooms|create_room|history|post|wait) ;;
  *) echo 'Usage: demodex-matrix list_rooms|create_room|history|post|wait [JSON arguments]' >&2; exit 2 ;;
esac
if [ "$#" -gt 2 ]; then
  echo 'Pass arguments as a single JSON object' >&2
  exit 2
fi
args='{}'
if [ "$#" -eq 2 ]; then args=$2; fi
deadline=()
if [ "$1" != wait ]; then deadline=(--max-time 150); fi
exec curl -q --silent --show-error --fail-with-body "${deadline[@]}" \
  --unix-socket "${DEMODEX_MATRIX_SOCKET:?Run inside your Demodex ACP session}" \
  --header 'Content-Type: application/json' --data-raw "$args" \
  "http://localhost/matrix_$1"
"#;

/// Each ACP connection owns a filesystem capability scoped to its session.
/// OpenSSH forwards the guest socket back to this owner-only host socket.
pub(crate) struct Bridge {
    directory: PathBuf,
    remote: String,
    listener: JoinHandle<()>,
}

impl Bridge {
    pub(crate) fn start(manager: Arc<Manager>, id: String) -> Result<Self> {
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        let directory = PathBuf::from("/tmp").join(format!("demodex-matrix-{nonce}"));
        std::fs::DirBuilder::new().mode(0o700).create(&directory)?;
        let socket = directory.join("bridge.sock");
        let listener = match UnixListener::bind(&socket) {
            Ok(listener) => listener,
            Err(error) => {
                let _ = std::fs::remove_dir(&directory);
                return Err(error).context("bind private Matrix guest bridge");
            }
        };
        let manager = Arc::downgrade(&manager);
        let listener = tokio::spawn(async move {
            let mut active = JoinSet::new();
            loop {
                tokio::select! {
                    accepted = listener.accept(), if active.len() < 8 => {
                        let Ok((stream, _)) = accepted else { break; };
                        let Some(manager) = manager.upgrade() else { break; };
                        let id = id.clone();
                        active.spawn(async move {
                            let service = hyper::service::service_fn(move |request| {
                                let (manager, id) = (manager.clone(), id.clone());
                                async move { Ok::<_, Infallible>(serve(&manager, &id, request).await) }
                            });
                            let _ = hyper::server::conn::http1::Builder::new()
                                .keep_alive(false)
                                .timer(hyper_util::rt::TokioTimer::new())
                                .serve_connection(TokioIo::new(stream), service).await;
                        });
                    }
                    _ = active.join_next(), if !active.is_empty() => {}
                }
            }
        });
        Ok(Self {
            directory,
            remote: format!("/tmp/demodex-matrix-{nonce}.sock"),
            listener,
        })
    }

    pub(crate) fn forward(&self) -> String {
        format!(
            "{}:{}",
            self.remote,
            self.directory.join("bridge.sock").display()
        )
    }

    pub(crate) fn launch(&self, agy: &str) -> String {
        // The socket has a random path and is bound by OpenSSH with mode 0600.
        // Leave agy in the foreground with ACP stdio and clean up our files at exit.
        format!(
            "umask 077; export DEMODEX_MATRIX_SOCKET={}; \
             [[ -S \"$DEMODEX_MATRIX_SOCKET\" && $(stat -c %a \"$DEMODEX_MATRIX_SOCKET\") == 600 ]] || exit 1; \
             matrix_bin=$(mktemp -d) || exit 1; \
             trap 'rm -f -- \"$matrix_bin/demodex-matrix\" \"$DEMODEX_MATRIX_SOCKET\"; rmdir -- \"$matrix_bin\"' EXIT; \
             printf %s {} > \"$matrix_bin/demodex-matrix\" && chmod 700 \"$matrix_bin/demodex-matrix\" || exit 1; \
             export PATH=\"$matrix_bin:$PATH\"; {}",
            sh(&self.remote),
            sh(SCRIPT),
            agy.strip_prefix("exec ").unwrap_or(agy)
        )
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.listener.abort();
        let _ = std::fs::remove_file(self.directory.join("bridge.sock"));
        let _ = std::fs::remove_dir(&self.directory);
    }
}

async fn serve(manager: &Manager, id: &str, request: Request<Incoming>) -> Response<Full<Bytes>> {
    let name = request.uri().path().trim_start_matches('/').to_owned();
    let (status, body) = if request.method() == Method::POST && super::is_tool(&name) {
        let result: Result<Value> = async {
            let bytes = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                Limited::new(
                    request.into_body(),
                    6 * super::format::MAX_CONTENT_BYTES + 1024,
                )
                .collect(),
            )
            .await?
            .map_err(|_| {
                anyhow::anyhow!("could not read Matrix CLI arguments within the size limit")
            })?
            .to_bytes();
            let arguments = serde_json::from_slice(&bytes)
                .context("expected a JSON object of Matrix CLI arguments")?;
            let matrix = manager.matrix.get().context("Matrix is disabled")?;
            matrix
                .call(
                    &manager.store,
                    id,
                    &name,
                    arguments,
                    &uuid::Uuid::new_v4().to_string(),
                )
                .await
        }
        .await;
        match result {
            Ok(value) => (StatusCode::OK, value),
            Err(error) => (
                StatusCode::BAD_REQUEST,
                json!({"error":format!("{error:#}")}),
            ),
        }
    } else {
        (
            StatusCode::NOT_FOUND,
            json!({"error":"unknown Matrix CLI operation"}),
        )
    };
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(Full::new(Bytes::from(format!("{body}\n"))))
        .unwrap()
}
