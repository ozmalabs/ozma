// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Server discovery and synthetic named-user sessions, scoped to the private fixture.
use super::*;
use ozma_controller_auth::users::{User, UserStore};
mod library;
pub(in super::super) mod tests;

const USERS: &str = "private/connection/users.json";
const ATTEMPTS: &str = "private/connection/logins";
const TTL: i64 = 43200;

pub(in super::super) fn viewer(worker: &Writer, id: &str) -> Option<User> {
    let users = if worker.root.join("media.env").is_file() {
        "state/users.json"
    } else {
        USERS
    };
    UserStore::open(worker.root.join(users)).get(id)
}
fn response(status: u16, body: Value) -> HttpResponse {
    HttpResponse::json(status, &body).header("cache-control", "no-store")
}
fn unavailable() -> HttpResponse {
    response(503, json!({"detail":"storage unavailable"}))
}
fn unauthorized() -> HttpResponse {
    response(401, json!({"error":"Authentication required"}))
}

fn document(u: &User, server: &str) -> Value {
    let name = if u.display_name.is_empty() {
        &u.username
    } else {
        &u.display_name
    };
    let password = !u.password_hash.is_empty();
    json!({"Name":name,"ServerId":server,"Id":u.id,"HasPassword":password,
        "HasConfiguredPassword":password,"HasConfiguredEasyPassword":false,
        "Policy":{"IsAdministrator":u.role=="owner","IsHidden":false,"IsDisabled":false,
            "EnableMediaPlayback":true,"EnableRemoteAccess":true,"EnableRemoteControlOfOtherUsers":false,
            "EnableSharedDeviceControl":false,"EnablePlaybackRemuxing":true,"ForceRemoteSourceTranscoding":false,
            "EnableContentDeletion":false,"EnableContentDownloading":true,"EnableSyncTranscoding":true,
            "EnableAudioPlaybackTranscoding":true,"EnableVideoPlaybackTranscoding":true,"EnableMediaConversion":true,
            "EnableLiveTvAccess":false,"EnableLiveTvManagement":false,"EnablePublicSharing":false,
            "EnableAllDevices":true,"EnabledDevices":[],"EnableAllFolders":true,"EnabledFolders":[]},
        "Configuration":{"RememberAudioSelections":false,"RememberSubtitleSelections":false}})
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Login {
    #[serde(alias = "Username")]
    username: String,
    #[serde(alias = "Pw")]
    password: String,
}

async fn login(worker: &Writer, cx: &Cx, request: HttpRequest, server: String) -> HttpResponse {
    let field = |key: &str| {
        request
            .header(key)
            .unwrap_or_default()
            .chars()
            .take(128)
            .collect::<String>()
    };
    let mut session = json!({"DeviceId":field("x-emby-device-id"),"DeviceName":field("x-emby-device-name"),
        "Client":field("x-emby-client"),"ServerId":server});
    let invalid = || response(422, json!({"detail":"Invalid login request"}));
    let Ok(bytes) = request.body.bytes().await else {
        return invalid();
    };
    let Ok(input) = serde_json::from_slice::<Login>(&bytes) else {
        return invalid();
    };
    if !(1..=128).contains(&input.username.chars().count())
        || !(1..=512).contains(&input.password.chars().count())
    {
        return invalid();
    }
    if !bound(worker, cx) {
        return unavailable();
    }
    let path = worker.root.join(USERS);
    let Ok(Ok(user)) = tokio::task::spawn_blocking(move || {
        UserStore::open(path).authenticate(&input.username, &input.password)
    })
    .await
    else {
        return unavailable();
    };
    let Some(user) = user else {
        return response(401, json!({"detail":"Invalid username or password"}));
    };
    let run = format!(
        "{:x}",
        Sha256::digest(worker.root.as_os_str().as_encoded_bytes())
    );
    let Ok(mut writer) = FixtureWriter::open(&worker.root.join("compat"), &run, &user.id) else {
        return unavailable();
    };
    if !bound(worker, cx) {
        return unavailable();
    }
    if fs::OpenOptions::new()
        .append(true)
        .open(worker.root.join(ATTEMPTS))
        .and_then(|mut f| f.write_all(b"L"))
        .is_err()
    {
        return unavailable();
    }
    let token = match writer.issue_login(TTL) {
        Ok(t) => t,
        Err(crate::jellyfin::mutations::Error::Limit) => {
            return response(
                429,
                json!({"detail":"Viewer compatibility token limit reached"}),
            )
            .header("retry-after", "60")
        }
        Err(_) => return unavailable(),
    };
    mutations::after_commit(worker);
    let doc = document(&user, &server);
    session["UserId"] = json!(user.id);
    session["UserName"] = doc["Name"].clone();
    response(
        200,
        json!({"User":doc,"SessionInfo":session,"AccessToken":token,"ServerId":server}),
    )
}

fn token(request: &HttpRequest) -> Option<&str> {
    let c = request.context.credential.as_ref()?;
    if c.name == "x-emby-token" {
        return Some(c.value.trim());
    }
    let (scheme, fields) = c.value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("MediaBrowser") {
        return None;
    }
    fields.split(',').find_map(|part| {
        let (key, value) = part.trim_start().split_once("=\"")?;
        let (value, _) = value.split_once('"')?;
        (key.eq_ignore_ascii_case("Token") && !value.contains('\\')).then_some(value)
    })
}

pub(in super::super) async fn dispatch(
    worker: &Writer,
    request: HttpRequest,
    cx: &Cx,
) -> HttpResponse {
    let route = request.route.as_str();
    let capabilities = CAPABILITIES.contains(&route);
    let protected = SERVER_PRIVATE.contains(&route) || JF_LIBRARY.contains(&route) || capabilities;
    let post = LOGIN.contains(&route) || capabilities;
    assert_eq!(
        request.method,
        if post { Method::Post } else { Method::Get }
    );
    if protected {
        credentials(&request, "jellyfin_token");
    } else {
        assert!(
            request.context.principal.is_none()
                && request.context.credential.is_none()
                && request.context.credentials.is_none()
        );
        for key in [
            "cookie",
            "authorization",
            "x-ozma-legacy-credential-authorization",
        ] {
            assert!(request.header(key).is_none());
        }
    }
    if !bound(worker, cx) {
        return unavailable();
    }
    let Ok(server) = stores::read(&worker.root.join("compat/compat.sqlite")).and_then(|db| {
        db.query_row(
            "SELECT value FROM compat_meta WHERE key='server_id'",
            [],
            |r| r.get::<_, String>(0),
        )
    }) else {
        return unavailable();
    };
    if post && !capabilities {
        return login(worker, cx, request, server).await;
    }
    let user = if protected {
        let Some(t) = token(&request).filter(|s| (1..=256).contains(&s.chars().count())) else {
            return unauthorized();
        };
        let Ok(id) = mutations::user(&worker.root, t) else {
            return unavailable();
        };
        let Some(u) = id.and_then(|id| viewer(worker, &id)) else {
            return unauthorized();
        };
        if capabilities {
            return library::extras::capabilities(worker, cx, request, &u.id).await;
        }
        if JF_LIBRARY.contains(&route) {
            return library::serve(worker, cx, &request, &u.id, &server);
        }
        Some(u)
    } else {
        None
    };
    let path = request.path.strip_prefix("/emby").unwrap_or(&request.path);
    let body = match path {
        "/System/Info/Public" | "/System/Info" => {
            json!({"LocalAddress":"","ServerName":"Ozma","Version":"10.10.7","ProductName":"Ozma","OperatingSystem":"Linux","Id":server,"StartupWizardCompleted":true,"SupportsLibraryMonitor":false})
        }
        "/System/Endpoint" => json!({"IsLocal":true,"IsInNetwork":true}),
        "/Branding/Configuration" => {
            json!({"LoginDisclaimer":"","CustomCss":"","SplashscreenEnabled":false})
        }
        "/QuickConnect/Enabled" => json!({"Enabled":false}),
        "/Users/Public" | "/users/public" => json!([]),
        _ => {
            let Some(user) = user else {
                return unauthorized();
            };
            if path != "/Users/Me" && path.strip_prefix("/Users/") != Some(&user.id) {
                return response(404, json!({"detail":"User not found"}));
            }
            document(&user, &server)
        }
    };
    response(200, body)
}
