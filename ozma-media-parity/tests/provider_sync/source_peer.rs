// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Each case runs first against Python and then against Rust on the same port.
use super::*;
use axum::{
    extract::State,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    Json, Router,
};
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Case {
    Ready,
    Outside,
    Link,
    SwappedSource,
    SwappedFile,
    SwappedItem,
    BadByte,
    BadRange,
    Revision,
    WrongViewer,
}
use Case::*;

struct Script {
    root: PathBuf,
    viewer: Viewer,
    case: Case,
    count: usize,
    invalid: bool,
    first: u8,
    size: usize,
}
type Shared = Arc<Mutex<Script>>;
pub struct Peer {
    pub addr: SocketAddr,
    script: Shared,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Peer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Peer {
    pub async fn new(root: PathBuf, viewer: Viewer, case: Case) -> Self {
        let file = fs::read(root.join("media/movie.mp4")).unwrap();
        let script = Arc::new(Mutex::new(Script {
            root,
            viewer,
            case,
            count: 0,
            invalid: false,
            first: file[0],
            size: file.len(),
        }));
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().fallback(handle).with_state(script.clone());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { addr, script, task }
    }
    pub fn check(&self, passes: usize) {
        let script = self.script.lock().unwrap();
        assert!(
            !script.invalid,
            "unexpected source request or credential placement"
        );
        assert_eq!(script.count, passes * script.length(), "{:?}", script.case);
    }
}
impl Script {
    fn length(&self) -> usize {
        match self.case {
            Outside | Link => 3,
            WrongViewer => 4,
            SwappedItem | SwappedFile => 8,
            SwappedSource => 9,
            _ => 10,
        }
    }
    fn reply(&mut self, method: Method, uri: Uri, headers: HeaderMap) -> Response {
        let n = self.count % self.length();
        let name = self.viewer.name();
        let expected = match n {
            0 | 1 | 3 | 6 => "/Users/Me".into(),
            2 => format!("/Items/{ITEM}?UserId={name}&Fields=Path"),
            4 | 7 => format!(
                "/Items/{ITEM}?UserId={name}&Fields=Path%2CProviderIds%2CProductionYear%2CType"
            ),
            5 | 8 => format!("/Items/{ITEM}/PlaybackInfo?UserId={name}"),
            _ => format!("/Videos/{ITEM}/stream?UserId={name}&Static=true&MediaSourceId=source1"),
        };
        let auth = format!(
            r#"MediaBrowser Client="Ozma", Device="Ozma Controller", DeviceId="ozma-controller", Version="1.0.0", Token="{}""#,
            self.viewer.token()
        );
        if method != Method::GET
            || uri.to_string() != expected
            || headers.get_all("authorization").iter().count() != 1
            || headers
                .get("authorization")
                .is_none_or(|v| v.as_bytes() != auth.as_bytes())
            || headers
                .iter()
                .any(|(k, v)| k != "authorization" && !contained(v.as_bytes()))
            || headers.contains_key("cookie")
            || headers.contains_key("transfer-encoding")
            || headers.contains_key("content-length")
            || headers.get_all("range").iter().count() != usize::from(n == 9)
            || (n == 9 && headers["range"] != "bytes=0-0")
        {
            self.invalid = true;
            return StatusCode::BAD_REQUEST.into_response();
        }
        let database = if self.count < self.length() {
            "reference.sqlite"
        } else {
            "sync.sqlite"
        };
        let open = || {
            Connection::open_with_flags(
                self.root.join(database),
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
            )
            .unwrap()
        };
        if n == 1 {
            // The first per-item request must already see the withdrawal.
            let live: usize = open()
                .query_row(
                    "SELECT count(*) FROM media_offer_grants
                WHERE principal_scope=? AND revoked_at IS NULL",
                    [self.viewer.scope()],
                    |r| r.get(0),
                )
                .unwrap();
            self.invalid |= live != 0;
        }
        self.count += 1;
        let path = self.root.join(match self.case {
            Outside => "outside.mp4",
            Link => "media/link.mp4",
            _ => "media/movie.mp4",
        });
        if n == 6 && self.case == SwappedFile {
            fs::rename(&path, self.root.join("original.mp4")).unwrap();
            std::os::unix::fs::symlink(self.root.join("outside.mp4"), &path).unwrap();
        }
        match n {
            0 | 1 | 3 | 6 => {
                let id = if self.case == WrongViewer && n == 3 {
                    "bob"
                } else {
                    name
                };
                Json(json!({"Id":id})).into_response()
            }
            2 | 4 | 7 => {
                let tmdb = if n == 7 && self.case == SwappedItem {
                    "999"
                } else {
                    "101"
                };
                Json(
                    json!({"Id":ITEM,"Type":"Movie","Name":"Synthetic","ProductionYear":2026,
                    "Path":path,"ProviderIds":{"Tmdb":tmdb}}),
                )
                .into_response()
            }
            5 | 8 => {
                let id = if n == 8 && self.case == SwappedSource {
                    "source2"
                } else {
                    "source1"
                };
                Json(json!({"MediaSources":[{"Id":id,"Path":path,"MediaStreams":[
                    {"Index":0,"Type":"Video","Codec":"MPEG4","Width":160,"Height":90},
                    {"Index":1,"Type":"Audio"}],"DirectStreamUrl":"private-sentinel"}]}))
                .into_response()
            }
            _ => {
                if self.case == Revision {
                    // Race the catalog revision after validation but before publication.
                    let changed = open()
                        .execute(
                            "UPDATE provider_media_items SET source_revision='revision-2'
                        WHERE provider='jellyfin' AND principal_scope=? AND provider_item_id=?",
                            [&self.viewer.scope(), ITEM],
                        )
                        .unwrap();
                    self.invalid |= changed != 1;
                }
                let start = usize::from(self.case == BadRange);
                (
                    StatusCode::PARTIAL_CONTENT,
                    [(
                        "content-range",
                        format!("bytes {start}-{start}/{}", self.size),
                    )],
                    vec![self.first ^ u8::from(self.case == BadByte)],
                )
                    .into_response()
            }
        }
    }
}
async fn handle(
    State(script): State<Shared>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    script.lock().unwrap().reply(method, uri, headers)
}
