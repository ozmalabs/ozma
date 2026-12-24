// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Ordered synthetic discovery peer, shared by isolated and worker tests.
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
    Generation,
    WrongViewer,
    Withdraw,
}
use Case::*;

struct Script {
    root: PathBuf,
    viewer: Viewer,
    requests: Vec<(usize, char, Case)>,
    worker: bool,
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
    pub(super) async fn launch(
        root: PathBuf,
        viewer: Viewer,
        requests: Vec<(usize, char, Case)>,
        worker: bool,
    ) -> Self {
        use std::io::Read;
        let mut file = fs::File::open(root.join("media/movie.mp4")).unwrap();
        let mut first = [0];
        file.read_exact(&mut first).unwrap();
        let script = Arc::new(Mutex::new(Script {
            root,
            viewer,
            requests,
            worker,
            count: 0,
            invalid: false,
            first: first[0],
            size: file.metadata().unwrap().len() as usize,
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
        assert_eq!(script.count, passes * script.requests.len());
    }
}
impl Script {
    fn reply(&mut self, method: Method, uri: Uri, headers: HeaderMap) -> Response {
        if self.count >= (if self.worker { 1 } else { 2 }) * self.requests.len() {
            self.invalid = true;
            return StatusCode::BAD_REQUEST.into_response();
        }
        let (n, key, case) = self.requests[self.count % self.requests.len()];
        let item = key.to_string().repeat(32);
        let name = self.viewer.name();
        let expected = match n {
            10..=15 => {
                let since = if n >= 14 {
                    "&MinDateLastSaved=2026-01-01T11:55:00%2B00:00"
                } else {
                    ""
                };
                let offset = if n >= 14 { 0 } else { n - 10 };
                format!("/Items?UserId={name}&Recursive=true&IncludeItemTypes=Movie,Series,Episode&Fields={FIELDS}{since}&StartIndex={offset}&Limit=1")
            }
            0 | 1 | 3 | 6 => "/Users/Me".into(),
            2 => format!("/Items/{item}?UserId={name}&Fields=Path"),
            4 | 7 => format!(
                "/Items/{item}?UserId={name}&Fields=Path%2CProviderIds%2CProductionYear%2CType"
            ),
            5 | 8 => format!("/Items/{item}/PlaybackInfo?UserId={name}"),
            _ => format!("/Videos/{item}/stream?UserId={name}&Static=true&MediaSourceId=source1"),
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
        let database = if self.worker {
            self.root.parent().unwrap().join("index/native.sqlite")
        } else if self.count < self.requests.len() {
            self.root.join("reference.sqlite")
        } else {
            self.root.join("sync.sqlite")
        };
        let open = || {
            Connection::open_with_flags(
                &database,
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
            )
            .unwrap()
        };
        if n == 1 {
            // The first per-item request must already see the withdrawal.
            let live: usize = open()
                .query_row(
                    "SELECT count(*) FROM media_offer_grants JOIN media_delivery_offers USING(principal_scope,offer_id)
                WHERE principal_scope=? AND revoked_at IS NULL AND json_extract(payload,'$.provider_item_id')=?",
                    [self.viewer.scope(),item.clone()],
                    |r| r.get(0),
                )
                .unwrap();
            self.invalid |= live != 0;
        }
        if n == 2 && case == Withdraw {
            let changed = open()
                .execute(
                    "UPDATE media_offer_grants SET revoked_at=valid_from
                WHERE principal_scope=?1 AND revoked_at IS NULL AND offer_id IN
                (SELECT offer_id FROM media_delivery_offers WHERE principal_scope=?1
                 AND json_extract(payload,'$.provider_item_id')=?2)",
                    [self.viewer.scope(), item.clone()],
                )
                .unwrap();
            self.invalid |= changed != 1;
        }
        self.count += 1;
        let path = self.root.join(match case {
            Outside => "outside.mp4".to_owned(),
            Link => "media/link.mp4".to_owned(),
            _ if key == 'a' => "media/movie.mp4".to_owned(),
            _ => format!("media/{key}.mp4"),
        });
        if n == 6 && case == SwappedFile {
            fs::rename(&path, self.root.join("original.mp4")).unwrap();
            std::os::unix::fs::symlink(self.root.join("outside.mp4"), &path).unwrap();
        }
        match n {
            10..=13 => {
                let title = if key == 'a' {
                    "Synthetic".to_owned()
                } else {
                    format!("Synthetic {key}")
                };
                Json(json!({"TotalRecordCount":4,"Items":[{"Id":item,"Type":"Movie","Name":title,
                    "ProductionYear":2026,"ProviderIds":{"Tmdb":(101+n-10).to_string()},
                    "RunTimeTicks":10_000_000,"UserData":{"Played":false,"PlaybackPositionTicks":3_219_999}}]})).into_response()
            }
            14 => Json(json!({"Items":[],"TotalRecordCount":0})).into_response(),
            15 => StatusCode::SERVICE_UNAVAILABLE.into_response(),
            0 | 1 | 3 | 6 => {
                let id = if case == WrongViewer && n == 3 {
                    "bob"
                } else {
                    name
                };
                Json(json!({"Id":id})).into_response()
            }
            2 | 4 | 7 => {
                let title = if key == 'a' {
                    "Synthetic".into()
                } else {
                    format!("Synthetic {key}")
                };
                let tmdb = if n == 7 && case == SwappedItem {
                    "999".into()
                } else {
                    (101 + key as u32 - 'a' as u32).to_string()
                };
                Json(
                    json!({"Id":item,"Type":"Movie","Name":title,"ProductionYear":2026,
                    "Path":path,"ProviderIds":{"Tmdb":tmdb}}),
                )
                .into_response()
            }
            5 | 8 => {
                let id = if n == 8 && case == SwappedSource {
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
                if case == Generation {
                    self.invalid |= open()
                        .execute(
                            "UPDATE media_sync_state SET snapshot_revision=snapshot_revision+1
                        WHERE provider='jellyfin' AND principal_scope=?",
                            [self.viewer.scope()],
                        )
                        .unwrap()
                        != 1;
                }
                if case == Revision {
                    // Race the catalog revision after validation but before publication.
                    let changed = open()
                        .execute(
                            "UPDATE provider_media_items SET source_revision='revision-2'
                        WHERE provider='jellyfin' AND principal_scope=? AND provider_item_id=?",
                            [self.viewer.scope(), item],
                        )
                        .unwrap();
                    self.invalid |= changed != 1;
                }
                let start = usize::from(case == BadRange);
                (
                    StatusCode::PARTIAL_CONTENT,
                    [(
                        "content-range",
                        format!("bytes {start}-{start}/{}", self.size),
                    )],
                    vec![self.first ^ u8::from(case == BadByte)],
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
