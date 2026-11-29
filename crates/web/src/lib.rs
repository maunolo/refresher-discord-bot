use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use axum::extract::{Request, State};
use axum::http::header::HOST;
use axum::http::Uri;
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::Router;
use refresher_core::config::WebConfig;
use refresher_core::link::BotLink;
use refresher_core::settings::GuildSettings;
use sqlx::SqlitePool;
use tower::ServiceExt;
use tower_http::services::{ServeDir, ServeFile};

mod api;
mod auth;
mod clips;
#[cfg(feature = "demo")]
pub mod demo;
mod error;
mod scoreboard;
mod session;
mod site;

use error::ApiError;

#[derive(Clone)]
pub struct AppState {
    pub db: SqlitePool,
    pub config: Arc<WebConfig>,
    pub http: reqwest::Client,
    pub link: Arc<dyn BotLink>,
    /// Settings of a server that never saved its own: the `.env` values.
    pub default_settings: GuildSettings,
    /// The public site's data, shared by the requests of one page load.
    pub site_cache: Arc<site::SiteCache>,
    /// Whether admins unlocked the site while `SITE_LOCK` is set.
    pub site_access: Arc<site::SiteAccess>,
}

pub fn router(state: AppState) -> Router {
    let static_dir = PathBuf::from(&state.config.static_dir);
    let public_site = PublicSite {
        router: site::router(state.clone()),
        hosts: Arc::new(state.config.site_hosts.clone()),
    };
    let api = Router::new()
        .route("/me", get(api::me))
        .route("/guilds/{guild_id}/camps", get(api::guild_camps).post(api::create_camp))
        .route("/guilds/{guild_id}/channels", get(api::guild_channels))
        .route("/guilds/{guild_id}/members", get(api::guild_members))
        .route("/guilds/{guild_id}/settings", get(api::guild_settings).put(api::save_guild_settings))
        .route("/guilds/{guild_id}/presets", get(api::guild_presets).post(api::create_preset))
        .route(
            "/guilds/{guild_id}/presets/{preset_id}",
            axum::routing::put(api::save_preset).delete(api::delete_preset),
        )
        .route("/guilds/{guild_id}/events", get(api::guild_events))
        .route("/guilds/{guild_id}/overlays", get(api::guild_overlays).post(api::reset_guild_overlays))
        .route("/overlay/{token}/votes", get(api::overlay_votes))
        .route("/overlay/{token}/ranking", get(api::overlay_ranking))
        .route("/overlay/{token}/names/{slot}", get(api::overlay_names))
        .route("/overlay/{token}/cameras/{stream}", get(api::overlay_cameras))
        .route("/guilds/{guild_id}/cameras", get(api::guild_cameras).put(api::save_guild_cameras))
        .route("/overlay/{token}/events", get(api::overlay_events))
        .route("/camps/{camp_id}", get(api::camp))
        .route("/camps/{camp_id}/matches", get(api::camp_matches))
        .route("/camps/{camp_id}/actions", post(api::act))
        .route("/matches/{match_id}", get(api::match_info))
        .merge(site::api_routes())
        .merge(scoreboard::api_routes())
        .merge(clips::api_routes())
        .fallback(|| async { ApiError::NotFound });
    let app = Router::new()
        .nest("/api", api)
        .route("/auth/login", get(auth::login))
        .route("/auth/callback", get(auth::callback))
        .route("/auth/logout", post(auth::logout))
        .with_state(state);
    let app = if static_dir.join("index.html").is_file() {
        // OBS overlays are their own page; the secret and the overlay are read from the path.
        // Other paths the server doesn't know get index.html, so the page can have its own routes.
        app.route_service("/overlay/{*rest}", ServeFile::new(static_dir.join("overlay.html")))
            .fallback_service(
                ServeDir::new(&static_dir).fallback(ServeFile::new(static_dir.join("index.html"))),
            )
    } else {
        app.route("/", get(placeholder_page))
    };
    app.layer(middleware::from_fn_with_state(public_site, to_public_site))
}

/// The public league site, served apart from the admin page.
#[derive(Clone)]
struct PublicSite {
    router: Router,
    /// Its own domains, lowercase and without a port.
    hosts: Arc<Vec<String>>,
}

/// The site answers everything on its own domains, and `/site/` on the admin page's, so it can be
/// checked before its domain points here.
async fn to_public_site(State(site): State<PublicSite>, mut request: Request, next: Next) -> Response {
    let host = request
        .headers()
        .get(HOST)
        .and_then(|h| h.to_str().ok())
        .or_else(|| request.uri().host())
        .map(|h| h.split(':').next().unwrap_or(h).to_ascii_lowercase());
    if host.is_some_and(|h| site.hosts.contains(&h)) {
        return site.router.oneshot(request).await.into_response();
    }
    let path = request.uri().path();
    if path == "/site" {
        return Redirect::permanent("/site/").into_response();
    }
    let Some(rest) = path.strip_prefix("/site/") else {
        return next.run(request).await;
    };
    let inner = match request.uri().query() {
        Some(query) => format!("/{rest}?{query}"),
        None => format!("/{rest}"),
    };
    match inner.parse::<Uri>() {
        Ok(uri) => {
            *request.uri_mut() = uri;
            site.router.oneshot(request).await.into_response()
        }
        Err(_) => ApiError::NotFound.into_response(),
    }
}

/// Serves the admin web page and its API until the server stops.
pub async fn run(
    config: WebConfig,
    default_settings: GuildSettings,
    db: SqlitePool,
    link: Arc<dyn BotLink>,
) -> Result<()> {
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()?;
    let listener = tokio::net::TcpListener::bind(&config.bind)
        .await
        .with_context(|| format!("could not listen on {}", config.bind))?;
    tracing::info!("web admin on {} (open {})", config.bind, config.public_url);
    if !PathBuf::from(&config.static_dir).join("index.html").is_file() {
        tracing::warn!(
            "no admin page in {}: run `npm install` and `npm run build` in web/",
            config.static_dir
        );
    }
    let state = AppState {
        db,
        config: Arc::new(config),
        http,
        link,
        default_settings,
        site_cache: Default::default(),
        site_access: Default::default(),
    };
    axum::serve(listener, router(state)).await?;
    Ok(())
}

/// Shown when the React page hasn't been built yet.
async fn placeholder_page() -> Html<&'static str> {
    Html(
        r##"<!doctype html>
<html lang="pt-BR">
<head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>Refresher League · Admin</title><link rel="icon" type="image/png" href="/favicon.png"></head>
<body style="margin: 0; padding: 40px 24px; font-family: system-ui, sans-serif; background: #0A1615; color: #E4F2EF;">
<h1>Refresher League · Admin</h1>
<p>A página ainda não foi compilada. Rode <code>npm install</code> e <code>npm run build</code> na pasta <code>web/</code>.</p>
<p><a href="/auth/login" style="color: #8CF5D2;">Entrar com Discord</a> · <a href="/api/me" style="color: #8CF5D2;">Ver minha sessão</a></p>
<form method="post" action="/auth/logout"><button type="submit">Sair</button></form>
</body>
</html>"##,
    )
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};

    use axum::body::{to_bytes, Body};
    use axum::http::{Request, StatusCode};
    use futures_util::StreamExt;
    use refresher_core::db::MatchPoints;
    use refresher_core::link::{BoxFuture, CampAction, Changes, Channel, GuildRole, Profile, ServerMember};
    use refresher_core::queue::{CampSize, Role};
    use sqlx::sqlite::SqlitePoolOptions;
    use tower::ServiceExt;

    use super::*;
    use crate::session::{AdminGuild, Session};

    #[derive(Default)]
    struct FakeLink {
        guilds: Vec<u64>,
        names: HashMap<u64, String>,
        /// What `act` was asked to do: (server, camp, action).
        actions: Mutex<Vec<(u64, String, CampAction)>>,
        /// When set, `act` fails with this message, like the bot refusing an action.
        refuse: Option<String>,
        changes: Changes,
        /// The test database, so `create_camp` can create one for real.
        db: OnceLock<SqlitePool>,
    }

    fn profile(name: &str) -> Profile {
        Profile {
            name: name.to_string(),
            avatar_url: String::new(),
        }
    }

    impl BotLink for FakeLink {
        fn in_guild(&self, guild_id: u64) -> bool {
            self.guilds.contains(&guild_id)
        }

        fn changes(&self) -> &Changes {
            &self.changes
        }

        fn profiles<'a>(
            &'a self,
            _guild_id: u64,
            user_ids: &'a [u64],
        ) -> BoxFuture<'a, HashMap<u64, Profile>> {
            Box::pin(async move {
                user_ids
                    .iter()
                    .filter_map(|id| self.names.get(id).map(|name| (*id, profile(name))))
                    .collect()
            })
        }

        fn text_channels(&self, guild_id: u64) -> Vec<Channel> {
            vec![Channel {
                id: guild_id * 10,
                name: "camp-deadlock".to_string(),
            }]
        }

        fn voice_channels(&self, guild_id: u64) -> Vec<Channel> {
            vec![Channel {
                id: guild_id * 10 + 1,
                name: "Queue".to_string(),
            }]
        }

        fn members(&self, _guild_id: u64) -> BoxFuture<'_, anyhow::Result<Vec<ServerMember>>> {
            Box::pin(async move {
                let mut found: Vec<ServerMember> = self
                    .names
                    .iter()
                    .map(|(id, name)| ServerMember {
                        id: *id,
                        profile: profile(name),
                        // Even IDs are players.
                        roles: if id % 2 == 0 { vec![70] } else { Vec::new() },
                    })
                    .collect();
                found.sort_by_key(|m| m.id);
                Ok(found)
            })
        }

        fn roles(&self, _guild_id: u64) -> Vec<GuildRole> {
            vec![GuildRole { id: 70, name: "Player".to_string() }]
        }

        fn queue_voice_members(&self, _guild_id: u64) -> BoxFuture<'_, Vec<u64>> {
            Box::pin(async { vec![5] })
        }

        fn create_camp<'a>(
            &'a self,
            guild_id: u64,
            channel_id: u64,
            size: CampSize,
        ) -> BoxFuture<'a, anyhow::Result<String>> {
            Box::pin(async move {
                let db = self.db.get().expect("test database");
                let camp = refresher_core::db::create_camp(
                    db,
                    guild_id as i64,
                    channel_id as i64,
                    size.target_size(),
                    size.match_size(),
                )
                .await?;
                Ok(camp.id)
            })
        }

        fn act<'a>(
            &'a self,
            guild_id: u64,
            camp_id: &'a str,
            action: CampAction,
        ) -> BoxFuture<'a, anyhow::Result<()>> {
            Box::pin(async move {
                self.actions
                    .lock()
                    .unwrap()
                    .push((guild_id, camp_id.to_string(), action));
                match &self.refuse {
                    Some(message) => Err(anyhow::anyhow!(message.clone())),
                    None => Ok(()),
                }
            })
        }
    }

    async fn test_state(link: FakeLink) -> AppState {
        test_state_with(Arc::new(link)).await
    }

    async fn test_state_with(link: Arc<FakeLink>) -> AppState {
        let db = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        refresher_core::db::migrate(&db).await.unwrap();
        let _ = link.db.set(db.clone());
        AppState {
            db,
            config: Arc::new(WebConfig {
                bind: "127.0.0.1:0".to_string(),
                public_url: "http://localhost:8080".to_string(),
                discord_client_id: "1".to_string(),
                discord_client_secret: "secret".to_string(),
                static_dir: "does-not-exist".to_string(),
                site_dir: "does-not-exist".to_string(),
                site_hosts: vec!["refresherleague.com.br".to_string()],
                site_guild_id: Some(111),
                site_lock: None,
                r2: None,
            }),
            http: reqwest::Client::new(),
            link,
            default_settings: GuildSettings {
                queue_voice_id: None,
                match1_hiddenking_voice_id: None,
                match1_archmother_voice_id: None,
                match2_hiddenking_voice_id: None,
                match2_archmother_voice_id: None,
                create_lobby: true,
                server_region: Some("SouthAmerica".to_string()),
                use_draft_tool: true,
                draft_timer_seconds: 30,
                draft_reserve_seconds: 90,
                draft_bans_per_team: 2,
                draft_view: refresher_core::draft::DraftView::Cinematic,
                dm_captains: true,
                checkin_channel_id: None,
            },
            site_cache: Default::default(),
            site_access: Default::default(),
        }
    }

    async fn post(state: &AppState, path: &str, token: Option<&str>, body: &str) -> (StatusCode, serde_json::Value) {
        send(state, Request::post(path), token, body).await
    }

    async fn put(state: &AppState, path: &str, token: Option<&str>, body: &str) -> (StatusCode, serde_json::Value) {
        send(state, Request::put(path), token, body).await
    }

    async fn send(
        state: &AppState,
        request: axum::http::request::Builder,
        token: Option<&str>,
        body: &str,
    ) -> (StatusCode, serde_json::Value) {
        let mut request = request.header("content-type", "application/json");
        if let Some(token) = token {
            request = request.header("cookie", format!("{}={token}", session::COOKIE_NAME));
        }
        let response = router(state.clone())
            .oneshot(request.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null))
    }

    async fn sign_in(state: &AppState, admin_of: &[u64]) -> String {
        session::create(
            &state.db,
            &Session {
                user_id: 42,
                display_name: "admin".to_string(),
                avatar: None,
                admin_guilds: admin_of
                    .iter()
                    .map(|id| AdminGuild {
                        id: *id,
                        name: format!("server {id}"),
                        icon: None,
                    })
                    .collect(),
            },
        )
        .await
        .unwrap()
    }

    async fn get(state: &AppState, path: &str, token: Option<&str>) -> (StatusCode, serde_json::Value) {
        let mut request = Request::get(path);
        if let Some(token) = token {
            request = request.header("cookie", format!("{}={token}", session::COOKIE_NAME));
        }
        let response = router(state.clone())
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null))
    }

    #[tokio::test]
    async fn api_needs_a_session() {
        let state = test_state(FakeLink::default()).await;
        assert_eq!(get(&state, "/api/me", None).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(get(&state, "/api/me", Some("not-a-token")).await.0, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn events_stream_changes_of_the_admins_server_only() {
        let link = Arc::new(FakeLink {
            guilds: vec![111, 222],
            ..FakeLink::default()
        });
        let state = test_state_with(link.clone()).await;
        let token = sign_in(&state, &[111]).await;
        let events = |guild_id: u64| {
            Request::get(format!("/api/guilds/{guild_id}/events"))
                .header("cookie", format!("{}={token}", session::COOKIE_NAME))
                .body(Body::empty())
                .unwrap()
        };
        let not_mine = router(state.clone()).oneshot(events(222)).await.unwrap();
        assert_eq!(not_mine.status(), StatusCode::NOT_FOUND);

        let response = router(state.clone()).oneshot(events(111)).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["content-type"], "text/event-stream");
        let mut body = response.into_body().into_data_stream();
        link.changes.notify(222);
        link.changes.notify(111);
        let chunk = tokio::time::timeout(Duration::from_secs(5), body.next())
            .await
            .expect("a change event")
            .expect("an open stream")
            .unwrap();
        let text = String::from_utf8(chunk.to_vec()).unwrap();
        assert_eq!(text, "event: change
data: 111

", "the other server's change isn't sent");
    }

    #[tokio::test]
    async fn overlay_links_come_from_admins_and_can_be_replaced() {
        let state = test_state(FakeLink {
            guilds: vec![111, 222],
            ..FakeLink::default()
        })
        .await;
        let token = sign_in(&state, &[111]).await;
        assert_eq!(get(&state, "/api/guilds/111/overlays", None).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(get(&state, "/api/guilds/222/overlays", Some(&token)).await.0, StatusCode::NOT_FOUND);

        let (status, body) = get(&state, "/api/guilds/111/overlays", Some(&token)).await;
        assert_eq!(status, StatusCode::OK);
        let url = body["vote_url"].as_str().unwrap().to_string();
        let secret = url
            .strip_prefix("http://localhost:8080/overlay/")
            .and_then(|rest| rest.strip_suffix("/votacao"))
            .unwrap()
            .to_string();
        assert_eq!(get(&state, "/api/guilds/111/overlays", Some(&token)).await.1["vote_url"], url);
        let (status, body) = get(&state, &format!("/api/overlay/{secret}/votes"), None).await;
        assert_eq!(status, StatusCode::OK, "no login needed");
        assert_eq!(body["votes"], serde_json::json!([]), "no camp yet");
        let events = |secret: &str| Request::get(format!("/api/overlay/{secret}/events")).body(Body::empty()).unwrap();
        let response = router(state.clone()).oneshot(events(&secret)).await.unwrap();
        assert_eq!(response.headers()["content-type"], "text/event-stream");

        let (status, body) = post(&state, "/api/guilds/111/overlays", Some(&token), "").await;
        assert_eq!(status, StatusCode::OK);
        assert_ne!(body["vote_url"], url);
        assert_eq!(
            get(&state, &format!("/api/overlay/{secret}/votes"), None).await.0,
            StatusCode::NOT_FOUND,
            "the old link stops working"
        );
        let response = router(state.clone()).oneshot(events(&secret)).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn camera_overlays_show_what_admins_pick() {
        let state = test_state(FakeLink {
            guilds: vec![111, 222],
            ..FakeLink::default()
        })
        .await;
        let token = sign_in(&state, &[111]).await;
        let config = r#"{
            "room": "camp farinha", "password": "segredo",
            "sources": [{"id": "QJSe8uW", "name": "haunter"}, {"id": "8hqFUc5", "name": "Farinha"}],
            "streams": [{"label": "Farinha", "left": "QJSe8uW", "right": "8hqFUc5"}, {"left": null, "right": "QJSe8uW"}]
        }"#;
        assert_eq!(put(&state, "/api/guilds/111/cameras", None, config).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(put(&state, "/api/guilds/222/cameras", Some(&token), config).await.0, StatusCode::NOT_FOUND);
        let (status, body) = put(&state, "/api/guilds/111/cameras", Some(&token), config).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["room"], "camp_farinha");
        assert_eq!(get(&state, "/api/guilds/111/cameras", Some(&token)).await.1, body);
        let bad = r#"{"sources": [{"id": "a"}], "streams": [{"left": "a", "right": "a"}, {}]}"#;
        assert_eq!(put(&state, "/api/guilds/111/cameras", Some(&token), bad).await.0, StatusCode::BAD_REQUEST);

        let (_, links) = get(&state, "/api/guilds/111/overlays", Some(&token)).await;
        let second = links["camera_urls"][1].as_str().unwrap();
        let secret = second
            .strip_prefix("http://localhost:8080/overlay/")
            .and_then(|rest| rest.strip_suffix("/cameras2"))
            .unwrap();
        let (status, body) = get(&state, &format!("/api/overlay/{secret}/cameras/1"), None).await;
        assert_eq!(status, StatusCode::OK, "no login needed");
        assert_eq!(body["password"], "segredo");
        assert_eq!(body["cameras"][0]["name"], "haunter");
        assert_eq!(body["cameras"][1]["id"], "8hqFUc5");
        let (_, body) = get(&state, &format!("/api/overlay/{secret}/cameras/2"), None).await;
        assert_eq!(body["cameras"], serde_json::json!([{"id": "QJSe8uW", "name": "haunter"}]));
        assert_eq!(get(&state, &format!("/api/overlay/{secret}/cameras/3"), None).await.0, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn clips_upload_to_the_bucket_and_play_per_stream() {
        let link = Arc::new(FakeLink {
            guilds: vec![111],
            ..FakeLink::default()
        });
        let state = test_state_with(link.clone()).await;
        let token = sign_in(&state, &[111]).await;
        let (status, body) = get(&state, "/api/guilds/111/clips", Some(&token)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["enabled"], false, "no bucket set up");
        let new = r#"{"title": "Kashi 1v3", "content_type": "video/mp4", "size_bytes": 1000}"#;
        assert_eq!(post(&state, "/api/guilds/111/clips", Some(&token), new).await.0, StatusCode::CONFLICT);

        let mut config = (*state.config).clone();
        config.r2 = Some(refresher_core::r2::R2Config {
            account_id: "acc".to_string(),
            access_key_id: "key".to_string(),
            secret_access_key: "secret".to_string(),
            bucket: "clips-bucket".to_string(),
        });
        let state = AppState { config: Arc::new(config), ..state };
        let bad = r#"{"title": "x", "content_type": "video/quicktime", "size_bytes": 1000}"#;
        assert_eq!(post(&state, "/api/guilds/111/clips", Some(&token), bad).await.0, StatusCode::BAD_REQUEST);
        let (status, body) = post(&state, "/api/guilds/111/clips", Some(&token), new).await;
        assert_eq!(status, StatusCode::OK);
        let clip_id = body["clip_id"].as_str().unwrap().to_string();
        let upload = body["upload_url"].as_str().unwrap();
        assert!(upload.starts_with(&format!("https://acc.r2.cloudflarestorage.com/clips-bucket/clips/111/{clip_id}.mp4?")), "{upload}");
        assert!(upload.contains("X-Amz-Signature="));

        // The browser uploads, then the server checks the bucket; here the check is skipped.
        refresher_core::clips::mark_ready(&state.db, 111, &clip_id, 1000, Some(30_000)).await.unwrap();
        let (_, body) = get(&state, "/api/guilds/111/clips", Some(&token)).await;
        assert_eq!(body["clips"][0]["title"], "Kashi 1v3");
        let play = format!("/api/guilds/111/clips/{clip_id}/play");
        assert_eq!(post(&state, &play, Some(&token), r#"{"streams": [4]}"#).await.0, StatusCode::BAD_REQUEST);
        let changes = link.changes().subscribe();
        let (status, body) = post(&state, &play, Some(&token), r#"{"streams": [2]}"#).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["playing"][0]["stream"], 2);
        assert_eq!(changes.len(), 1, "open overlays hear about it");

        let secret = refresher_core::db::overlay_token(&state.db, 111).await.unwrap();
        let (status, body) = get(&state, &format!("/api/overlay/{secret}/replay/2"), None).await;
        assert_eq!(status, StatusCode::OK, "no login needed");
        assert_eq!(body["playing"]["title"], "Kashi 1v3");
        assert!(body["playing"]["url"].as_str().unwrap().contains("X-Amz-Signature="));
        let (_, body) = get(&state, &format!("/api/overlay/{secret}/replay/1"), None).await;
        assert_eq!(body["playing"], serde_json::Value::Null);
        assert_eq!(get(&state, &format!("/api/overlay/{secret}/replay/4"), None).await.0, StatusCode::NOT_FOUND);

        let (status, body) = post(&state, "/api/guilds/111/replay/stop", Some(&token), r#"{"streams": [1, 2]}"#).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["playing"], serde_json::json!([]));
    }

    #[tokio::test]
    async fn the_site_shows_numbered_replays_and_keeps_the_rest_private() {
        let state = test_state(FakeLink::default()).await;
        let mut config = (*state.config).clone();
        config.r2 = Some(refresher_core::r2::R2Config {
            account_id: "acc".to_string(),
            access_key_id: "key".to_string(),
            secret_access_key: "secret".to_string(),
            bucket: "clips-bucket".to_string(),
        });
        let state = AppState { config: Arc::new(config), ..state };
        let mut ids = Vec::new();
        for (guild, title) in [(111, "dia 1 - 2"), (111, "dia 1 - 1"), (111, "Kashi 1v3"), (222, "1")] {
            let clip = refresher_core::clips::create(&state.db, guild, title, "video/mp4", 1000).await.unwrap();
            refresher_core::clips::mark_ready(&state.db, guild, &clip.id, 1000, Some(30_000)).await.unwrap();
            ids.push(clip.id);
        }
        let uploading = refresher_core::clips::create(&state.db, 111, "dia 1 - 3", "video/mp4", 1000).await.unwrap();
        ids.push(uploading.id);

        let (status, _, body) = fetch(&state, site_request("/api/replays").body(Body::empty()).unwrap()).await;
        assert_eq!(status, StatusCode::OK);
        let replays: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(replays.as_array().unwrap().len(), 2);
        assert_eq!(replays[0]["dia"], 1);
        assert_eq!(replays[0]["partida"], 1);
        assert_eq!(replays[1]["url"], format!("replays/{}", ids[0]));
        let (_, _, body) = fetch(&state, site_request("/replays.js").body(Body::empty()).unwrap()).await;
        assert!(body.contains("window.REPLAYS = ["), "{body}");
        assert!(!body.contains("X-Amz"), "no signed links on the page");

        let video = |id: &str| site_request(&format!("/replays/{id}")).body(Body::empty()).unwrap();
        let (status, headers, _) = fetch(&state, video(&ids[0])).await;
        assert_eq!(status, StatusCode::TEMPORARY_REDIRECT);
        let location = headers["location"].to_str().unwrap();
        assert!(location.contains(&format!("clips/111/{}.mp4?", ids[0])), "{location}");
        assert!(location.contains("X-Amz-Signature="));
        assert_eq!(headers["cache-control"], "no-store");
        for private in &ids[2..] {
            assert_eq!(fetch(&state, video(private)).await.0, StatusCode::NOT_FOUND);
        }
    }

    #[tokio::test]
    async fn pause_screen_counts_down_on_the_replay_overlay() {
        let link = Arc::new(FakeLink {
            guilds: vec![111],
            ..FakeLink::default()
        });
        let state = test_state_with(link.clone()).await;
        let token = sign_in(&state, &[111]).await;
        let bad = r#"{"streams": [1], "duration_ms": 0}"#;
        assert_eq!(post(&state, "/api/guilds/111/pause/start", Some(&token), bad).await.0, StatusCode::BAD_REQUEST);
        let changes = link.changes().subscribe();
        let start = r#"{"streams": [2], "duration_ms": 300000, "message": "Voltamos já"}"#;
        let (status, body) = post(&state, "/api/guilds/111/pause/start", Some(&token), start).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["pauses"][0]["stream"], 2);
        assert_eq!(changes.len(), 1, "open overlays hear about it");

        let secret = refresher_core::db::overlay_token(&state.db, 111).await.unwrap();
        let (status, body) = get(&state, &format!("/api/overlay/{secret}/replay/2"), None).await;
        assert_eq!(status, StatusCode::OK, "works without the R2 bucket");
        assert_eq!(body["pause"]["message"], "Voltamos já");
        assert!(body["pause"]["remaining_ms"].as_i64().unwrap() > 290_000);
        let (_, body) = get(&state, &format!("/api/overlay/{secret}/replay/1"), None).await;
        assert_eq!(body["pause"], serde_json::Value::Null);

        let add = r#"{"streams": [2], "delta_ms": 60000}"#;
        let (_, body) = post(&state, "/api/guilds/111/pause/add", Some(&token), add).await;
        assert_eq!(body["pauses"][0]["duration_ms"], 360_000);
        let (_, body) = post(&state, "/api/guilds/111/pause/stop", Some(&token), r#"{"streams": [2]}"#).await;
        assert_eq!(body["pauses"], serde_json::json!([]));
    }

    #[tokio::test]
    async fn replay_overlay_plays_at_the_volume_admins_set() {
        let link = Arc::new(FakeLink {
            guilds: vec![111],
            ..FakeLink::default()
        });
        let state = test_state_with(link.clone()).await;
        let token = sign_in(&state, &[111]).await;
        let secret = refresher_core::db::overlay_token(&state.db, 111).await.unwrap();
        let (_, body) = get(&state, &format!("/api/overlay/{secret}/replay/2"), None).await;
        assert_eq!(body["volume"], 100, "full volume until set");

        let loud = r#"{"streams": [2], "volume": 150}"#;
        assert_eq!(post(&state, "/api/guilds/111/volume", Some(&token), loud).await.0, StatusCode::BAD_REQUEST);
        let changes = link.changes().subscribe();
        let (status, body) = post(&state, "/api/guilds/111/volume", Some(&token), r#"{"streams": [2], "volume": 35}"#).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body["volumes"],
            serde_json::json!([{"stream": 1, "volume": 100}, {"stream": 2, "volume": 35}, {"stream": 3, "volume": 100}])
        );
        assert_eq!(changes.len(), 1, "open overlays hear about it");

        let (_, body) = get(&state, &format!("/api/overlay/{secret}/replay/2"), None).await;
        assert_eq!(body["volume"], 35);
        let (_, body) = get(&state, "/api/guilds/111/volume", Some(&token)).await;
        assert_eq!(body["volumes"][1]["volume"], 35);
    }

    #[tokio::test]
    async fn names_overlay_lists_each_team_of_the_slots_match() {
        use refresher_core::db;
        let state = test_state(FakeLink {
            guilds: vec![111],
            names: HashMap::from([(1, "kaze".to_string()), (2, "Bia".to_string()), (3, "ana".to_string()), (4, "Zed".to_string())]),
            ..FakeLink::default()
        })
        .await;
        let pool = &state.db;
        let secret = db::overlay_token(pool, 111).await.unwrap();
        let names = |slot: i64| format!("/api/overlay/{secret}/names/{slot}");
        let (status, body) = get(&state, &names(2), None).await;
        assert_eq!(status, StatusCode::OK, "no login needed");
        assert_eq!(body, serde_json::json!({"match_id": null, "teams": []}), "no camp yet");

        let camp = db::create_camp(pool, 111, 900, 4, 4).await.unwrap();
        db::add_players(pool, &camp.id, &[1, 2, 3, 4]).await.unwrap();
        db::start_queue(pool, &camp.id).await.unwrap();
        let (_, match_id) = db::create_match_in_slot(pool, &camp.id, 111, db::MatchPoints::default(), Some(2))
            .await
            .unwrap();
        let (_, body) = get(&state, &names(2), None).await;
        assert_eq!(body["match_id"], match_id);
        let teams = body["teams"].as_array().unwrap();
        assert_eq!((teams[0]["side"].as_str(), teams[1]["side"].as_str()), (Some("hiddenking"), Some("archmother")));
        for team in teams {
            let names: Vec<&str> = team["names"].as_array().unwrap().iter().map(|n| n.as_str().unwrap()).collect();
            assert_eq!(names.len(), 2);
            let mut sorted = names.clone();
            sorted.sort_by_key(|n| n.to_lowercase());
            assert_eq!(names, sorted, "alphabetical, not by pick");
        }
        let mut everyone: Vec<&str> = teams.iter().flat_map(|t| t["names"].as_array().unwrap()).map(|n| n.as_str().unwrap()).collect();
        everyone.sort();
        assert_eq!(everyone, ["Bia", "Zed", "ana", "kaze"]);

        assert_eq!(get(&state, &names(1), None).await.1["match_id"], serde_json::Value::Null, "slot 1 is free");
        assert_eq!(get(&state, &names(3), None).await.0, StatusCode::NOT_FOUND);
        let (_, links) = get(&state, "/api/guilds/111/overlays", Some(&sign_in(&state, &[111]).await)).await;
        assert_eq!(links["names_urls"][1], format!("http://localhost:8080/overlay/{secret}/nomes2"));
    }

    #[tokio::test]
    async fn vote_overlay_shows_who_voted_but_not_how_and_keeps_the_last_vote() {
        use refresher_core::db;
        let state = test_state(FakeLink {
            guilds: vec![111],
            names: HashMap::from([(1, "kaze".to_string()), (2, "kami".to_string())]),
            ..FakeLink::default()
        })
        .await;
        let pool = &state.db;
        let camp = db::create_camp(pool, 111, 900, 4, 4).await.unwrap();
        db::add_players(pool, &camp.id, &[1, 2, 3, 4]).await.unwrap();
        db::set_s_rank(pool, &camp.id, &[1]).await.unwrap();
        db::set_player_role(pool, &camp.id, 1, Some(Role::Tank)).await.unwrap();
        db::start_queue(pool, &camp.id).await.unwrap();
        let (_, match_id) = db::create_match(pool, &camp.id, 111, db::MatchPoints::default()).await.unwrap();
        db::vote_refresh_choice(pool, &match_id, 1, true).await.unwrap();
        let path = format!("/api/overlay/{}/votes", db::overlay_token(pool, 111).await.unwrap());

        let (status, body) = get(&state, &path, None).await;
        assert_eq!(status, StatusCode::OK);
        let vote = &body["votes"][0];
        assert_eq!(vote["match_id"], match_id);
        assert_eq!(vote["state"], "open");
        assert_eq!((vote["needed"].as_u64(), vote["voted"].as_u64(), vote["total"].as_u64()), (Some(2), Some(1), Some(4)));
        assert_eq!(vote["refresh"], 1);
        let teams = vote["teams"].as_array().unwrap();
        assert_eq!((teams[0]["side"].as_str(), teams[1]["side"].as_str()), (Some("hiddenking"), Some("archmother")));
        let players: Vec<&serde_json::Value> = teams.iter().flat_map(|t| t["players"].as_array().unwrap()).collect();
        assert_eq!(players.len(), 4);
        let kaze = players.iter().find(|p| p["user_id"] == "1").unwrap();
        assert_eq!((kaze["name"].as_str(), kaze["voted"].as_bool()), (Some("kaze"), Some(true)));
        assert_eq!((kaze["s_rank"].as_bool(), kaze["role"].as_str(), kaze["captain"].as_bool()), (Some(true), Some("tank"), Some(true)));
        assert_eq!(players.iter().filter(|p| p["voted"] == true).count(), 1);
        let kazes_team = teams.iter().find(|t| t["players"].as_array().unwrap().iter().any(|p| p["user_id"] == "1")).unwrap();
        assert_eq!(kazes_team["refresh"], 1, "the side's Refresh votes count");
        for player in &players {
            let mut keys: Vec<&String> = player.as_object().unwrap().keys().collect();
            keys.sort();
            assert_eq!(keys, ["avatar_url", "captain", "name", "role", "s_rank", "ss_rank", "user_id", "voted"], "no vote choice");
        }
        let unnamed = players.iter().find(|p| p["user_id"] == "3").unwrap();
        assert_eq!(unnamed["name"], "3", "Discord couldn't find them");

        db::close_voting(pool, &camp.id, &match_id).await.unwrap();
        assert_eq!(get(&state, &path, None).await.1["votes"][0]["state"], "kept");
        db::set_manual_draft(pool, &match_id).await.unwrap();
        let after_draft = get(&state, &path, None).await.1;
        assert_eq!((after_draft["votes"][0]["match_id"].as_str(), after_draft["votes"][0]["state"].as_str()), (Some(match_id.as_str()), Some("kept")), "stays once the draft starts");
        db::start_live_match(pool, &match_id, None, None).await.unwrap();
        db::report_winner(pool, &camp.id, &match_id, "hiddenking", None).await.unwrap();
        let finished = get(&state, &path, None).await.1;
        assert_eq!((finished["votes"][0]["match_id"].as_str(), finished["votes"][0]["state"].as_str()), (Some(match_id.as_str()), Some("kept")), "and once the match ends");
        assert_eq!(finished["votes"][0]["voted"], 1);
        let (_, next) = db::create_match(pool, &camp.id, 111, db::MatchPoints::default()).await.unwrap();
        let replaced = get(&state, &path, None).await.1;
        assert_eq!(replaced["votes"].as_array().unwrap().len(), 1, "until the next match in its slot");
        assert_eq!((replaced["votes"][0]["match_id"].as_str(), replaced["votes"][0]["state"].as_str()), (Some(next.as_str()), Some("open")));
    }

    /// Plays the next match of a 1v1 test camp, Hiddenking winning. Returns (match, winner, loser).
    async fn play_1v1(pool: &SqlitePool, camp_id: &str, winner_mvp: bool) -> (String, i64, i64) {
        use refresher_core::db;
        let (_, match_id) = db::create_match(pool, camp_id, 111, db::MatchPoints::default()).await.unwrap();
        db::close_voting(pool, camp_id, &match_id).await.unwrap();
        db::start_live_match(pool, &match_id, None, None).await.unwrap();
        let info = db::load_match_info(pool, &match_id, 111).await.unwrap();
        let side = |side: &str| info.players.iter().find(|p| p.side == side).unwrap().user_id;
        let (winner, loser) = (side("hiddenking"), side("archmother"));
        db::report_winner(pool, camp_id, &match_id, "hiddenking", winner_mvp.then_some(winner))
            .await
            .unwrap();
        (match_id, winner, loser)
    }

    #[tokio::test]
    async fn ranking_overlay_ranks_and_tracks_the_latest_result() {
        use refresher_core::db;
        let state = test_state(FakeLink {
            guilds: vec![111],
            ..FakeLink::default()
        })
        .await;
        let pool = &state.db;
        let path = format!("/api/overlay/{}/ranking", db::overlay_token(pool, 111).await.unwrap());
        let (status, body) = get(&state, &path, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!((body["camp_id"].is_null(), body["players"].as_array().unwrap().len()), (true, 0));

        // A 1v1 test camp: two matches, so all four play once.
        let camp = db::create_camp(pool, 111, 900, 4, 2).await.unwrap();
        db::add_players(pool, &camp.id, &[1, 2, 3, 4]).await.unwrap();
        db::start_queue(pool, &camp.id).await.unwrap();
        let (first, w1, l1) = play_1v1(pool, &camp.id, false).await;
        let row = |body: &serde_json::Value, id: i64| {
            body["players"].as_array().unwrap().iter().find(|p| p["user_id"] == id.to_string()).unwrap().clone()
        };

        let (_, body) = get(&state, &path, None).await;
        assert_eq!(body["match_count"], 1);
        let leader = row(&body, w1);
        assert_eq!((leader["place"].as_u64(), leader["points"].as_i64()), (Some(1), Some(1)));
        assert_eq!((leader["wins"].as_i64(), leader["played"].as_i64()), (Some(1), Some(1)));
        assert_eq!(leader["scored_last"], true);
        assert!(body["players"].as_array().unwrap().iter().all(|p| p["moved"].is_null()), "nothing to compare yet");
        assert_eq!(row(&body, l1)["place"], 3, "behind the two who haven't played: fewer matches");

        // Results are timed to the second: move the first back so the order is unambiguous.
        sqlx::query("UPDATE camp_matches SET completed_at = completed_at - 60 WHERE id = ?")
            .bind(&first)
            .execute(pool)
            .await
            .unwrap();
        let (_, w2, l2) = play_1v1(pool, &camp.id, true).await;
        assert!(![w1, l1].contains(&w2), "the two who waited play the second match");

        let (_, body) = get(&state, &path, None).await;
        let places: Vec<(i64, u64, i64, bool)> = [w2, w1, l1, l2]
            .iter()
            .map(|id| {
                let p = row(&body, *id);
                (*id, p["place"].as_u64().unwrap(), p["moved"].as_i64().unwrap(), p["scored_last"].as_bool().unwrap())
            })
            .collect();
        // The MVP breaks the tie at one point; the first winner drops to second, the losers share
        // third (l1 was already there).
        assert_eq!(places, [(w2, 1, 1, true), (w1, 2, -1, false), (l1, 3, 0, false), (l2, 3, -1, false)]);
        assert_eq!(body["players"][0]["user_id"], w2.to_string(), "best first");
        assert_eq!(row(&body, w2)["mvps"], 1);

        db::end_camp(pool, &camp.id).await.unwrap();
        let (_, body) = get(&state, &path, None).await;
        assert_eq!((body["ended"].as_bool(), body["camp_id"].as_str()), (Some(true), Some(camp.id.as_str())));
        assert_eq!(body["players"].as_array().unwrap().len(), 4, "the final ranking stays up");
    }

    #[tokio::test]
    async fn unknown_api_paths_are_json_404s() {
        let state = test_state(FakeLink::default()).await;
        let (status, body) = get(&state, "/api/nope", None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["error"], "não encontrado");
    }

    #[tokio::test]
    async fn expired_session_is_rejected() {
        let state = test_state(FakeLink::default()).await;
        let token = sign_in(&state, &[111]).await;
        sqlx::query("UPDATE web_sessions SET expires_at = 0")
            .execute(&state.db)
            .await
            .unwrap();
        assert_eq!(get(&state, "/api/me", Some(&token)).await.0, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn me_lists_managed_servers_the_bot_is_in() {
        let state = test_state(FakeLink {
            guilds: vec![111],
            ..FakeLink::default()
        })
        .await;
        let token = sign_in(&state, &[111, 222]).await;
        let (status, body) = get(&state, "/api/me", Some(&token)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["user"]["id"], "42");
        let ids: Vec<&str> = body["guilds"]
            .as_array()
            .unwrap()
            .iter()
            .map(|g| g["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["111"]);
    }

    #[tokio::test]
    async fn admins_only_see_camps_of_their_servers() {
        let state = test_state(FakeLink {
            guilds: vec![111, 222],
            names: HashMap::from([(5, "kaze".to_string())]),
            ..FakeLink::default()
        })
        .await;
        let mine = refresher_core::db::create_camp(&state.db, 111, 900, 24, 12).await.unwrap();
        let other = refresher_core::db::create_camp(&state.db, 222, 901, 24, 12).await.unwrap();
        refresher_core::db::add_players(&state.db, &mine.id, &[5, 6]).await.unwrap();
        let token = sign_in(&state, &[111]).await;

        let (status, body) = get(&state, "/api/guilds/111/camps", Some(&token)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body[0]["id"], mine.id.as_str());
        assert_eq!(body[0]["channel_id"], "900");

        let (status, body) = get(&state, &format!("/api/camps/{}", mine.id.to_lowercase()), Some(&token)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["guild_id"], "111");
        assert_eq!(body["status"], "signup");
        assert_eq!(body["refresh_votes"], 6);
        assert_eq!(body["members"]["5"]["name"], "kaze");
        assert!(body["members"].get("6").is_none());

        assert_eq!(get(&state, "/api/guilds/222/camps", Some(&token)).await.0, StatusCode::NOT_FOUND);
        assert_eq!(
            get(&state, &format!("/api/camps/{}", other.id), Some(&token)).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(get(&state, "/api/matches/ZZZZZZ", Some(&token)).await.0, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn actions_run_on_the_bot_and_return_the_camp() {
        let link = Arc::new(FakeLink::default());
        let state = test_state_with(link.clone()).await;
        let camp = refresher_core::db::create_camp(&state.db, 111, 900, 24, 12).await.unwrap();
        let token = sign_in(&state, &[111]).await;

        let path = format!("/api/camps/{}/actions", camp.id.to_lowercase());
        let body = r#"{"type": "report_winner", "match_id": "R4T8WN", "side": "archmother"}"#;
        let (status, response) = post(&state, &path, Some(&token), body).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(response["id"], camp.id.as_str());

        let (status, _) = post(&state, &path, Some(&token), r#"{"type": "create_match"}"#).await;
        assert_eq!(status, StatusCode::OK);
        let worth_more = r#"{"type": "create_match", "win_points": 3, "loss_points": 1, "slot": 2}"#;
        assert_eq!(post(&state, &path, Some(&token), worth_more).await.0, StatusCode::OK);
        for finals in ["enter_finals", "leave_finals"] {
            let body = format!(r#"{{"type": "{finals}"}}"#);
            assert_eq!(post(&state, &path, Some(&token), &body).await.0, StatusCode::OK);
        }
        let close = r#"{"type": "close_vote", "match_id": "R4T8WN"}"#;
        assert_eq!(post(&state, &path, Some(&token), close).await.0, StatusCode::OK);
        let refresh = r#"{"type": "refresh_teams", "match_id": "r4t8wn"}"#;
        assert_eq!(post(&state, &path, Some(&token), refresh).await.0, StatusCode::OK);

        let actions = link.actions.lock().unwrap();
        assert_eq!(
            *actions,
            [
                (
                    111,
                    camp.id.clone(),
                    CampAction::ReportWinner {
                        match_id: "R4T8WN".to_string(),
                        side: "archmother".to_string(),
                        mvp_user_id: None,
                    }
                ),
                (
                    111,
                    camp.id.clone(),
                    CampAction::CreateMatch {
                        points: MatchPoints { win: 1, loss: 0 },
                        slot: None
                    }
                ),
                (
                    111,
                    camp.id.clone(),
                    CampAction::CreateMatch {
                        points: MatchPoints { win: 3, loss: 1 },
                        slot: Some(2)
                    }
                ),
                (111, camp.id.clone(), CampAction::EnterFinals),
                (111, camp.id.clone(), CampAction::LeaveFinals),
                (
                    111,
                    camp.id.clone(),
                    CampAction::CloseVote {
                        match_id: "R4T8WN".to_string()
                    }
                ),
                (
                    111,
                    camp.id.clone(),
                    CampAction::RefreshTeams {
                        match_id: "r4t8wn".to_string()
                    }
                ),
            ]
        );
    }

    #[tokio::test]
    async fn actions_are_limited_to_managed_servers() {
        let link = Arc::new(FakeLink::default());
        let state = test_state_with(link.clone()).await;
        let other = refresher_core::db::create_camp(&state.db, 222, 901, 24, 12).await.unwrap();
        let token = sign_in(&state, &[111]).await;
        let path = format!("/api/camps/{}/actions", other.id);

        assert_eq!(post(&state, &path, None, r#"{"type": "create_match"}"#).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(
            post(&state, &path, Some(&token), r#"{"type": "create_match"}"#).await.0,
            StatusCode::NOT_FOUND
        );
        assert!(link.actions.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn bad_actions_never_reach_the_bot() {
        let link = Arc::new(FakeLink::default());
        let state = test_state_with(link.clone()).await;
        let camp = refresher_core::db::create_camp(&state.db, 111, 900, 24, 12).await.unwrap();
        let token = sign_in(&state, &[111]).await;
        let path = format!("/api/camps/{}/actions", camp.id);

        let bad_side = r#"{"type": "report_winner", "match_id": "R4T8WN", "side": "everyone"}"#;
        assert!(post(&state, &path, Some(&token), bad_side).await.0.is_client_error());
        assert!(post(&state, &path, Some(&token), r#"{"type": "delete_everything"}"#)
            .await
            .0
            .is_client_error());
        for points in [r#""win_points": 11"#, r#""loss_points": -1"#] {
            let body = format!(r#"{{"type": "create_match", {points}}}"#);
            assert_eq!(post(&state, &path, Some(&token), &body).await.0, StatusCode::BAD_REQUEST);
        }
        assert!(link.actions.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn refused_actions_come_back_as_conflicts() {
        let state = test_state(FakeLink {
            refuse: Some("Espere a votação de Refresh terminar antes do draft.".to_string()),
            ..FakeLink::default()
        })
        .await;
        let camp = refresher_core::db::create_camp(&state.db, 111, 900, 24, 12).await.unwrap();
        let token = sign_in(&state, &[111]).await;
        let (status, body) = post(
            &state,
            &format!("/api/camps/{}/actions", camp.id),
            Some(&token),
            r#"{"type": "start_draft", "match_id": "R4T8WN"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["error"], "Espere a votação de Refresh terminar antes do draft.");
    }

    #[tokio::test]
    async fn camps_are_created_in_managed_servers_only() {
        let state = test_state(FakeLink {
            guilds: vec![111, 222],
            ..FakeLink::default()
        })
        .await;
        let token = sign_in(&state, &[111]).await;

        let (status, body) = post(
            &state,
            "/api/guilds/111/camps",
            Some(&token),
            r#"{"channel_id": "1110", "size": "30"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(body["status"], "signup");
        assert_eq!(body["target_size"], 30);
        assert_eq!(body["match_size"], 12);
        assert_eq!(body["channel_id"], "1110");
        assert_eq!(body["queue_voice"], serde_json::json!(["5"]));

        let bad_size = r#"{"channel_id": "1110", "size": "7"}"#;
        assert_eq!(post(&state, "/api/guilds/111/camps", Some(&token), bad_size).await.0, StatusCode::BAD_REQUEST);
        let other = r#"{"channel_id": "2220", "size": "24"}"#;
        assert_eq!(post(&state, "/api/guilds/222/camps", Some(&token), other).await.0, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn selections_are_saved_per_server_and_fill_a_new_camp() {
        let link = Arc::new(FakeLink {
            guilds: vec![111, 222],
            ..FakeLink::default()
        });
        let state = test_state_with(link.clone()).await;
        let token = sign_in(&state, &[111]).await;
        let path = "/api/guilds/111/presets";

        let (status, body) = get(&state, path, Some(&token)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["presets"], serde_json::json!([]));

        let preset = r#"{"name": "Quinta", "players": [
            {"user_id": "5", "rank": "ss", "role": "tank"},
            {"user_id": "6", "rank": null, "role": null}
        ]}"#;
        let (status, body) = post(&state, path, Some(&token), preset).await;
        assert_eq!(status, StatusCode::OK);
        let saved = &body["presets"][0];
        assert_eq!((saved["name"].as_str(), saved["players"][0]["rank"].as_str()), (Some("Quinta"), Some("ss")));
        let id = saved["id"].as_i64().unwrap();

        let renamed = r#"{"name": "Sexta", "players": [{"user_id": "5", "rank": "s", "role": "carry"}]}"#;
        let (status, body) = put(&state, &format!("{path}/{id}"), Some(&token), renamed).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!((body["presets"][0]["name"].as_str(), body["presets"][0]["players"].as_array().unwrap().len()), (Some("Sexta"), 1));
        let bad = r#"{"name": "X", "players": [{"user_id": "5", "rank": "a", "role": null}]}"#;
        assert_eq!(post(&state, path, Some(&token), bad).await.0, StatusCode::BAD_REQUEST);
        assert_eq!(get(&state, "/api/guilds/222/presets", Some(&token)).await.0, StatusCode::NOT_FOUND);

        let camp = format!(r#"{{"channel_id": "1110", "size": "24", "preset_id": {id}}}"#);
        let (status, body) = post(&state, "/api/guilds/111/camps", Some(&token), &camp).await;
        assert_eq!(status, StatusCode::CREATED);
        let camp_id = body["id"].as_str().unwrap().to_string();
        let actions = link.actions.lock().unwrap().clone();
        assert_eq!(actions, [(111, camp_id, CampAction::ApplyPreset { preset_id: id })]);

        let missing = r#"{"channel_id": "1110", "size": "24", "preset_id": 999}"#;
        assert_eq!(post(&state, "/api/guilds/111/camps", Some(&token), missing).await.0, StatusCode::BAD_REQUEST);

        let request = Request::delete(format!("{path}/{id}"));
        assert_eq!(send(&state, request, Some(&token), "").await.0, StatusCode::OK);
        assert_eq!(get(&state, path, Some(&token)).await.1["presets"], serde_json::json!([]));
    }

    #[tokio::test]
    async fn channels_and_members_need_a_managed_server() {
        let state = test_state(FakeLink {
            guilds: vec![111, 222],
            names: HashMap::from([(5, "kaze".to_string()), (6, "kami".to_string()), (7, "zeca".to_string())]),
            ..FakeLink::default()
        })
        .await;
        let token = sign_in(&state, &[111]).await;

        let (status, body) = get(&state, "/api/guilds/111/channels", Some(&token)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body[0]["id"], "1110");

        let (status, body) = get(&state, "/api/guilds/111/members", Some(&token)).await;
        assert_eq!(status, StatusCode::OK);
        let names: Vec<&str> = body["members"].as_array().unwrap().iter().map(|m| m["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["kaze", "kami", "zeca"]);
        assert_eq!(body["members"][0]["id"], "5");
        // Each member's roles, and the server's, so the page can show only players.
        let roles: Vec<&serde_json::Value> = body["members"].as_array().unwrap().iter().map(|m| &m["roles"]).collect();
        assert_eq!(roles, [&serde_json::json!([]), &serde_json::json!(["70"]), &serde_json::json!([])]);
        assert_eq!(body["roles"], serde_json::json!([{"id": "70", "name": "Player"}]));

        assert_eq!(get(&state, "/api/guilds/222/channels", Some(&token)).await.0, StatusCode::NOT_FOUND);
        assert_eq!(get(&state, "/api/guilds/222/members", Some(&token)).await.0, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn roster_actions_carry_user_ids() {
        let link = Arc::new(FakeLink::default());
        let state = test_state_with(link.clone()).await;
        let camp = refresher_core::db::create_camp(&state.db, 111, 900, 4, 2).await.unwrap();
        let token = sign_in(&state, &[111]).await;
        let path = format!("/api/camps/{}/actions", camp.id);

        let add = r#"{"type": "add_players", "user_ids": ["307688453406064641", "5"]}"#;
        assert_eq!(post(&state, &path, Some(&token), add).await.0, StatusCode::OK);
        let s_rank = r#"{"type": "set_s_rank", "user_id": "5", "s_rank": true}"#;
        assert_eq!(post(&state, &path, Some(&token), s_rank).await.0, StatusCode::OK);
        let ss_rank = r#"{"type": "set_ss_rank", "user_id": "5", "ss_rank": true}"#;
        assert_eq!(post(&state, &path, Some(&token), ss_rank).await.0, StatusCode::OK);
        let role = r#"{"type": "set_role", "user_id": "5", "role": "support"}"#;
        assert_eq!(post(&state, &path, Some(&token), role).await.0, StatusCode::OK);
        let no_role = r#"{"type": "set_role", "user_id": "5", "role": null}"#;
        assert_eq!(post(&state, &path, Some(&token), no_role).await.0, StatusCode::OK);
        let bad_role = r#"{"type": "set_role", "user_id": "5", "role": "jungle"}"#;
        assert_eq!(post(&state, &path, Some(&token), bad_role).await.0, StatusCode::BAD_REQUEST);
        let bad = r#"{"type": "remove_player", "user_id": "not-an-id"}"#;
        assert_eq!(post(&state, &path, Some(&token), bad).await.0, StatusCode::BAD_REQUEST);
        let remove = r#"{"type": "remove_player", "user_id": "5"}"#;
        assert_eq!(post(&state, &path, Some(&token), remove).await.0, StatusCode::OK);
        let restore = r#"{"type": "restore_player", "user_id": "5"}"#;
        assert_eq!(post(&state, &path, Some(&token), restore).await.0, StatusCode::OK);
        let cancel = r#"{"type": "cancel_match", "match_id": "ABC123"}"#;
        assert_eq!(post(&state, &path, Some(&token), cancel).await.0, StatusCode::OK);
        for checkin in [
            r#"{"type": "post_checkin"}"#,
            r#"{"type": "set_checked_in", "user_id": "5", "checked_in": true}"#,
            r#"{"type": "stop_checkin"}"#,
        ] {
            assert_eq!(post(&state, &path, Some(&token), checkin).await.0, StatusCode::OK, "{checkin}");
        }

        let actions = link.actions.lock().unwrap();
        assert_eq!(
            actions.iter().map(|a| a.2.clone()).collect::<Vec<_>>(),
            [
                CampAction::AddPlayers {
                    user_ids: vec![307688453406064641, 5]
                },
                CampAction::SetSRank { user_id: 5, s_rank: true },
                CampAction::SetSsRank { user_id: 5, ss_rank: true },
                CampAction::SetRole { user_id: 5, role: Some(Role::Support) },
                CampAction::SetRole { user_id: 5, role: None },
                CampAction::RemovePlayer { user_id: 5 },
                CampAction::RestorePlayer { user_id: 5 },
                CampAction::CancelMatch { match_id: "ABC123".to_string() },
                CampAction::PostCheckin,
                CampAction::SetCheckedIn { user_id: 5, checked_in: true },
                CampAction::StopCheckin,
            ]
        );
    }

    #[tokio::test]
    async fn queue_order_and_reminders_go_to_the_bot() {
        let link = Arc::new(FakeLink::default());
        let state = test_state_with(link.clone()).await;
        let camp = refresher_core::db::create_camp(&state.db, 111, 900, 4, 2).await.unwrap();
        let token = sign_in(&state, &[111]).await;
        let path = format!("/api/camps/{}/actions", camp.id);

        let reorder = r#"{"type": "reorder_queue", "user_ids": ["7", "5", "6"]}"#;
        assert_eq!(post(&state, &path, Some(&token), reorder).await.0, StatusCode::OK);
        let remind = r#"{"type": "remind_voters", "match_id": "R4T8WN"}"#;
        assert_eq!(post(&state, &path, Some(&token), remind).await.0, StatusCode::OK);
        let points = r#"{"type": "adjust_points", "user_id": "5", "delta": -2}"#;
        assert_eq!(post(&state, &path, Some(&token), points).await.0, StatusCode::OK);
        let winner = r#"{"type": "report_winner", "match_id": "R4T8WN", "side": "hiddenking", "mvp_user_id": "6"}"#;
        assert_eq!(post(&state, &path, Some(&token), winner).await.0, StatusCode::OK);
        let mvp = r#"{"type": "change_mvp", "match_id": "R4T8WN", "user_id": "7"}"#;
        assert_eq!(post(&state, &path, Some(&token), mvp).await.0, StatusCode::OK);
        let bad_mvp = r#"{"type": "change_mvp", "match_id": "R4T8WN", "user_id": "seven"}"#;
        assert_eq!(post(&state, &path, Some(&token), bad_mvp).await.0, StatusCode::BAD_REQUEST);
        let bad = r#"{"type": "reorder_queue", "user_ids": ["7", "x"]}"#;
        assert_eq!(post(&state, &path, Some(&token), bad).await.0, StatusCode::BAD_REQUEST);

        let actions = link.actions.lock().unwrap();
        assert_eq!(
            actions.iter().map(|a| a.2.clone()).collect::<Vec<_>>(),
            [
                CampAction::ReorderQueue { user_ids: vec![7, 5, 6] },
                CampAction::RemindVoters {
                    match_id: "R4T8WN".to_string()
                },
                CampAction::AdjustPoints { user_id: 5, delta: -2 },
                CampAction::ReportWinner {
                    match_id: "R4T8WN".to_string(),
                    side: "hiddenking".to_string(),
                    mvp_user_id: Some(6),
                },
                CampAction::ChangeMvp {
                    match_id: "R4T8WN".to_string(),
                    user_id: 7,
                },
            ]
        );
    }

    #[tokio::test]
    async fn match_list_stats_and_discord_links() {
        let state = test_state(FakeLink {
            guilds: vec![111],
            ..FakeLink::default()
        })
        .await;
        let db = &state.db;
        let camp = refresher_core::db::create_camp(db, 111, 900, 4, 4).await.unwrap();
        refresher_core::db::add_players(db, &camp.id, &[1, 2, 3, 4]).await.unwrap();
        refresher_core::db::start_queue(db, &camp.id).await.unwrap();
        let (_, first) = refresher_core::db::create_match(db, &camp.id, 111, refresher_core::db::MatchPoints::default()).await.unwrap();
        refresher_core::db::set_match_message_id(db, &first, 555).await.unwrap();
        refresher_core::db::close_voting(db, &camp.id, &first).await.unwrap();
        refresher_core::db::start_live_match(db, &first, None, None).await.unwrap();
        let mvp = refresher_core::db::load_match_info(db, &first, 111)
            .await
            .unwrap()
            .players
            .iter()
            .find(|p| p.side == "archmother")
            .map(|p| p.user_id);
        refresher_core::db::report_winner(db, &camp.id, &first, "archmother", mvp).await.unwrap();
        let (_, second) = refresher_core::db::create_match(db, &camp.id, 111, refresher_core::db::MatchPoints::default()).await.unwrap();
        let token = sign_in(&state, &[111]).await;

        let (status, body) = get(&state, &format!("/api/camps/{}/matches", camp.id), Some(&token)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body[0]["id"], second.as_str());
        assert_eq!(body[0]["number"], serde_json::Value::Null);
        assert_eq!(body[0]["discord_url"], "https://discord.com/channels/111/900");
        assert_eq!(body[1]["id"], first.as_str());
        assert_eq!(body[1]["number"], 1);
        assert_eq!(body[1]["winner_side"], "archmother");
        assert_eq!(body[1]["discord_url"], "https://discord.com/channels/111/900/555");

        let (_, camp_body) = get(&state, &format!("/api/camps/{}", camp.id), Some(&token)).await;
        let players = camp_body["players"].as_array().unwrap();
        assert!(players.iter().all(|p| p["matches_played"] == 1));
        assert_eq!(players.iter().filter(|p| p["wins"] == 1).count(), 2);
        assert_eq!(camp_body["discord_url"], "https://discord.com/channels/111/900");
        assert_eq!(camp_body["draft_tool"], true);
        let mvp = mvp.unwrap().to_string();
        assert_eq!(body[1]["mvp_user_id"], mvp.as_str());
        assert_eq!(camp_body["recent_matches"][0]["mvp_user_id"], mvp.as_str());
        assert_eq!(camp_body["recent_matches"][0]["mvp_changeable"], true);
        assert_eq!(players.iter().filter(|p| p["mvps"] == 1).count(), 1);
        assert!(players.iter().all(|p| p["points_adjusted"] == 0));

        let other = sign_in(&state, &[222]).await;
        assert_eq!(
            get(&state, &format!("/api/camps/{}/matches", camp.id), Some(&other)).await.0,
            StatusCode::NOT_FOUND
        );
    }

    #[tokio::test]
    async fn settings_are_per_server_and_checked() {
        let state = test_state(FakeLink {
            guilds: vec![111, 222],
            ..FakeLink::default()
        })
        .await;
        let token = sign_in(&state, &[111]).await;

        let (status, body) = get(&state, "/api/guilds/111/settings", Some(&token)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["saved"], false);
        assert_eq!(body["create_lobby"], true, "the .env values until saved");
        assert_eq!(body["server_region"], "SouthAmerica");
        assert_eq!(body["voice_channels"][0]["id"], "1111");
        assert_eq!(body["draft_timers"], serde_json::json!([0, 15, 30, 45, 60, 90]));

        let form = r#"{"queue_voice_id": "1111", "match1_hiddenking_voice_id": null,
            "match1_archmother_voice_id": "", "match2_hiddenking_voice_id": null,
            "match2_archmother_voice_id": null, "create_lobby": false,
            "server_region": "  Europe ", "draft_timer_seconds": 45}"#;
        let (status, body) = put(&state, "/api/guilds/111/settings", Some(&token), form).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["saved"], true);
        let (_, body) = get(&state, "/api/guilds/111/settings", Some(&token)).await;
        assert_eq!(body["queue_voice_id"], "1111");
        assert_eq!(body["match1_archmother_voice_id"], serde_json::Value::Null);
        assert_eq!(body["create_lobby"], false);
        assert_eq!(body["server_region"], "Europe");
        assert_eq!(body["draft_timer_seconds"], 45);
        assert_eq!(body["use_draft_tool"], true, "left out of the form: stays on");
        assert_eq!(
            (&body["draft_reserve_seconds"], &body["draft_bans_per_team"], &body["draft_view"], &body["dm_captains"]),
            (&serde_json::json!(90), &serde_json::json!(2), &serde_json::json!("cinematic"), &serde_json::json!(true)),
            "the draft options left out keep their defaults"
        );
        assert_eq!(body["draft_reserves"], serde_json::json!([0, 30, 60, 90, 120, 180, 300, 600]));
        assert_eq!(body["max_draft_bans"], 3);

        let options = form.replace(
            "\"draft_timer_seconds\": 45",
            "\"draft_timer_seconds\": 45, \"draft_reserve_seconds\": 180, \"draft_bans_per_team\": 0, \"draft_view\": \"competitive\", \"dm_captains\": false",
        );
        assert_eq!(put(&state, "/api/guilds/111/settings", Some(&token), &options).await.0, StatusCode::OK);
        let (_, body) = get(&state, "/api/guilds/111/settings", Some(&token)).await;
        assert_eq!(
            (&body["draft_reserve_seconds"], &body["draft_bans_per_team"], &body["draft_view"], &body["dm_captains"]),
            (&serde_json::json!(180), &serde_json::json!(0), &serde_json::json!("competitive"), &serde_json::json!(false))
        );
        for bad in [
            options.replace("\"draft_reserve_seconds\": 180", "\"draft_reserve_seconds\": 100"),
            options.replace("\"draft_bans_per_team\": 0", "\"draft_bans_per_team\": 4"),
            options.replace("\"competitive\"", "\"wide\""),
        ] {
            assert_eq!(put(&state, "/api/guilds/111/settings", Some(&token), &bad).await.0, StatusCode::BAD_REQUEST, "{bad}");
        }

        // The check-in channel is one of the server's text channels, or none.
        assert_eq!(body["text_channels"][0]["id"], "1110");
        assert_eq!(body["checkin_channel_id"], serde_json::Value::Null);
        let checkin = form.replace("\"draft_timer_seconds\": 45", "\"draft_timer_seconds\": 45, \"checkin_channel_id\": \"1110\"");
        assert_eq!(put(&state, "/api/guilds/111/settings", Some(&token), &checkin).await.0, StatusCode::OK);
        assert_eq!(get(&state, "/api/guilds/111/settings", Some(&token)).await.1["checkin_channel_id"], "1110");
        let elsewhere = checkin.replace("\"1110\"", "\"2220\"");
        assert_eq!(put(&state, "/api/guilds/111/settings", Some(&token), &elsewhere).await.0, StatusCode::BAD_REQUEST);

        let manual = form.replace("\"create_lobby\": false", "\"create_lobby\": false, \"use_draft_tool\": false");
        assert_eq!(put(&state, "/api/guilds/111/settings", Some(&token), &manual).await.0, StatusCode::OK);
        assert_eq!(get(&state, "/api/guilds/111/settings", Some(&token)).await.1["use_draft_tool"], false);

        let elsewhere = form.replace("\"1111\"", "\"2221\"");
        assert_eq!(put(&state, "/api/guilds/111/settings", Some(&token), &elsewhere).await.0, StatusCode::BAD_REQUEST);
        let odd_timer = form.replace("45", "50");
        assert_eq!(put(&state, "/api/guilds/111/settings", Some(&token), &odd_timer).await.0, StatusCode::BAD_REQUEST);
        assert_eq!(get(&state, "/api/guilds/111/settings", Some(&token)).await.1["draft_timer_seconds"], 45);
        assert_eq!(get(&state, "/api/guilds/222/settings", Some(&token)).await.0, StatusCode::NOT_FOUND);
        assert_eq!(put(&state, "/api/guilds/222/settings", Some(&token), form).await.0, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn login_sends_the_browser_to_discord() {
        let state = test_state(FakeLink::default()).await;
        let response = router(state)
            .oneshot(Request::get("/auth/login").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let location = response.headers()["location"].to_str().unwrap();
        assert!(location.starts_with("https://discord.com/oauth2/authorize?client_id=1&"));
        assert!(location.contains("redirect_uri=http%3A%2F%2Flocalhost%3A8080%2Fauth%2Fcallback"));
        assert!(location.contains("scope=identify+guilds"));
        let cookie = response.headers()["set-cookie"].to_str().unwrap();
        assert!(cookie.starts_with("refresher_oauth_state="));
        assert!(cookie.contains("HttpOnly"));
    }

    #[tokio::test]
    async fn callback_rejects_a_forged_state() {
        let state = test_state(FakeLink::default()).await;
        let response = router(state)
            .oneshot(
                Request::get("/auth/callback?code=abc&state=forged")
                    .header("cookie", "refresher_oauth_state=real")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    /// The status, headers and text of any response, e.g. a public site page.
    async fn fetch(state: &AppState, request: Request<Body>) -> (StatusCode, axum::http::HeaderMap, String) {
        let response = router(state.clone()).oneshot(request).await.unwrap();
        let (parts, body) = response.into_parts();
        let body = to_bytes(body, usize::MAX).await.unwrap();
        (parts.status, parts.headers, String::from_utf8_lossy(&body).into_owned())
    }

    fn site_request(path: &str) -> axum::http::request::Builder {
        Request::get(path).header("host", "RefresherLeague.com.br:443")
    }

    /// A finished 1v1 in server 111 with Deadlock's scoreboard saved: the winner (Hidden King) on
    /// Steam account 1001, the loser on 1002. Returns the camp, the match and both players.
    async fn finished_with_scoreboard(state: &AppState) -> (String, String, i64, i64) {
        use refresher_core::{db, stats};
        let pool = &state.db;
        let camp = db::create_camp(pool, 111, 900, 4, 2).await.unwrap();
        db::add_players(pool, &camp.id, &[1, 2, 3, 4]).await.unwrap();
        db::start_queue(pool, &camp.id).await.unwrap();
        let (match_id, winner, loser) = play_1v1(pool, &camp.id, true).await;
        let player = |account_id: u64, team: usize, hero: &str| stats::ScoreboardPlayer {
            account_id,
            team,
            steam_name: Some(format!("steam{account_id}")),
            hero_id: 1,
            hero: hero.to_string(),
            hero_image: None,
            kills: 22,
            deaths: 3,
            assists: 8,
            souls: 60_123,
            damage: 55_000,
            objective_damage: 13_000,
            healing: 979,
            items: vec![stats::ScoreboardItem {
                id: 9,
                name: "Knockdown".to_string(),
                slot: "spirit".to_string(),
                tier: Some(2),
                active: true,
                image: None,
            }],
        };
        let board = stats::Scoreboard {
            deadlock_match_id: 139086680,
            start_time: 1794919042,
            duration_s: 2026,
            winning_team: 0,
            players: vec![player(1001, 0, "Wraith"), player(1002, 1, "Paige")],
        };
        sqlx::query("UPDATE match_stats SET status = 'ready', deadlock_match_id = ?, data = ? WHERE match_id = ?")
            .bind(139086680_i64)
            .bind(serde_json::to_string(&board).unwrap())
            .bind(&match_id)
            .execute(pool)
            .await
            .unwrap();
        stats::set_account_link(pool, 111, 1001, Some(winner)).await.unwrap();
        (camp.id, match_id, winner, loser)
    }

    #[tokio::test]
    async fn site_info_is_edited_by_admins_of_the_site_server() {
        let state = test_state(FakeLink {
            guilds: vec![111, 222],
            ..FakeLink::default()
        })
        .await;
        let mine = refresher_core::db::create_camp(&state.db, 111, 900, 24, 12).await.unwrap();
        let other = refresher_core::db::create_camp(&state.db, 222, 901, 24, 12).await.unwrap();
        let token = sign_in(&state, &[111, 222]).await;
        let path = format!("/api/camps/{}/site", mine.id);

        let (_, me) = get(&state, "/api/me", Some(&token)).await;
        assert_eq!(me["site"]["guild_id"], "111");
        assert_eq!(me["site"]["url"], "https://refresherleague.com.br/");
        let (_, not_site_admin) = get(&state, "/api/me", Some(&sign_in(&state, &[222]).await)).await;
        assert!(not_site_admin["site"].is_null());

        let (status, body) = get(&state, &path, Some(&token)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!((body["published"].as_bool(), body["finished_matches"].as_u64()), (Some(false), Some(0)));
        assert_eq!(body["info"]["premiacao"]["pt"], "A definir");
        // Only the site's server has a site.
        let other_path = format!("/api/camps/{}/site", other.id);
        assert_eq!(get(&state, &other_path, Some(&token)).await.0, StatusCode::NOT_FOUND);

        let (status, body) = put(&state, &path, Some(&token), r#"{"info": "no"}"#).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body["error"].as_str().unwrap().starts_with("Dados inválidos"));
        let info = r#"{"info": {"data": {"pt": " 28 e 29 de novembro "}}}"#;
        let (status, body) = put(&state, &path, Some(&token), info).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["info"]["data"]["pt"], "28 e 29 de novembro");
        assert_eq!(body["info"]["data"]["en"], "TBD");

        let (status, body) = post(&state, &format!("{path}/publish"), Some(&token), "{}").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["published"], true);
    }

    #[tokio::test]
    async fn the_site_shows_the_published_camps_ranking_and_scoreboards() {
        let names = [(1, "kaze"), (2, "lia"), (3, "rui"), (4, "eva")];
        let state = test_state(FakeLink {
            guilds: vec![111],
            names: names.iter().map(|(id, n)| (*id, n.to_string())).collect(),
            ..FakeLink::default()
        })
        .await;
        let token = sign_in(&state, &[111]).await;
        let (camp_id, _, winner, _) = finished_with_scoreboard(&state).await;
        let name = |id: i64| names[(id - 1) as usize].1;

        // Nothing published yet: an empty site, with every card still to be decided.
        let (status, headers, body) = fetch(&state, site_request("/api/matches").body(Body::empty()).unwrap()).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["access-control-allow-origin"], "*");
        assert_eq!(body, r#"{"partidas":[],"itens":{}}"#);
        let (_, _, body) = fetch(&state, site_request("/info.js").body(Body::empty()).unwrap()).await;
        assert!(body.contains("window.INFO = {") && body.contains("\"A definir\""));

        post(&state, &format!("/api/camps/{camp_id}/site/publish"), Some(&token), "{}").await;
        let (status, _, body) = fetch(&state, site_request("/api/matches").body(Body::empty()).unwrap()).await;
        assert_eq!(status, StatusCode::OK);
        let matches: serde_json::Value = serde_json::from_str(&body).unwrap();
        let first = &matches["partidas"][0];
        assert_eq!((first["id"].as_u64(), first["vencedor"].as_u64()), (Some(139086680), Some(0)));
        assert_eq!(first["mvp"], name(winner));
        assert_eq!(first["times"][0]["classe"], "king");
        // The linked account shows the member's Discord name; the other its Steam name.
        assert_eq!(first["times"][0]["jogadores"][0]["nome"], name(winner));
        assert_eq!(first["times"][1]["jogadores"][0]["nome"], "steam1002");
        assert_eq!(first["times"][0]["jogadores"][0]["almas"], "60k");
        assert_eq!(matches["itens"]["knockdown"]["tipo"], "spirit");

        let (_, _, body) = fetch(&state, site_request("/api/ranking").body(Body::empty()).unwrap()).await;
        let ranking: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(ranking.as_array().unwrap().len(), 4);
        assert_eq!(ranking[0]["nome"], name(winner));
        assert_eq!((ranking[0]["posicao"].as_u64(), ranking[0]["pontos"].as_i64()), (Some(1), Some(1)));
        assert_eq!((ranking[0]["mvps"].as_i64(), ranking[0]["vitorias"].as_i64()), (Some(1), Some(1)));

        // The pages' scripts carry the same data.
        let (_, _, body) = fetch(&state, site_request("/partida.js").body(Body::empty()).unwrap()).await;
        assert!(body.contains("window.PARTIDAS = {") && body.contains("\"steam1002\""));
        let (_, _, body) = fetch(&state, site_request("/jogadores.js").body(Body::empty()).unwrap()).await;
        assert!(body.contains("window.JOGADORES = [") && body.contains(&format!("\"{}\"", name(winner))));

        // The admin page's domain has the site under /site/, and none of the admin page on the site's.
        let (status, _, _) = fetch(&state, Request::get("/site/api/ranking").body(Body::empty()).unwrap()).await;
        assert_eq!(status, StatusCode::OK);
        let (status, headers, _) = fetch(&state, Request::get("/site").body(Body::empty()).unwrap()).await;
        assert_eq!(status, StatusCode::PERMANENT_REDIRECT);
        assert_eq!(headers["location"], "/site/");
        let (status, _, _) = fetch(&state, site_request("/api/me").body(Body::empty()).unwrap()).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        // The old staff panel's link opens the dashboard.
        let (status, headers, _) = fetch(&state, site_request("/staff/").body(Body::empty()).unwrap()).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(headers["location"], "http://localhost:8080/#/site");
    }

    #[tokio::test]
    async fn admins_give_match_ids_and_link_steam_accounts() {
        let state = test_state(FakeLink {
            guilds: vec![111, 222],
            ..FakeLink::default()
        })
        .await;
        let token = sign_in(&state, &[111]).await;
        let (_, match_id, winner, loser) = finished_with_scoreboard(&state).await;
        let path = format!("/api/matches/{match_id}/stats");

        let (status, body) = get(&state, &path, Some(&token)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!((body["status"].as_str(), body["deadlock_match_id"].as_str()), (Some("ready"), Some("139086680")));
        assert_eq!(body["scoreboard"]["winner_side"], "hiddenking");
        let players = body["scoreboard"]["players"].as_array().unwrap();
        assert_eq!(players[0]["side"], "hiddenking");
        assert_eq!(players[0]["user_id"], winner.to_string());
        assert!(players[1]["user_id"].is_null());

        // Link the other account; then unlink it.
        let link = "/api/guilds/111/deadlock-accounts/1002";
        assert_eq!(put(&state, link, Some(&token), &format!(r#"{{"user_id": "{loser}"}}"#)).await.0, StatusCode::OK);
        let (_, body) = get(&state, &path, Some(&token)).await;
        assert_eq!(body["scoreboard"]["players"][1]["user_id"], loser.to_string());
        put(&state, link, Some(&token), r#"{"user_id": null}"#).await;
        let (_, body) = get(&state, &path, Some(&token)).await;
        assert!(body["scoreboard"]["players"][1]["user_id"].is_null());
        assert_eq!(
            put(&state, "/api/guilds/222/deadlock-accounts/1002", Some(&token), r#"{"user_id": null}"#).await.0,
            StatusCode::NOT_FOUND
        );

        // A new ID starts a fresh lookup; anything else is refused.
        let (status, body) = put(&state, &path, Some(&token), r#"{"deadlock_match_id": "abc"}"#).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body["error"].as_str().unwrap().contains("número"));
        let (status, body) = put(&state, &path, Some(&token), r#"{"deadlock_match_id": " #139086681 "}"#).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!((body["status"].as_str(), body["deadlock_match_id"].as_str()), (Some("pending"), Some("139086681")));
        assert_eq!(get(&state, &path, Some(&sign_in(&state, &[222]).await)).await.0, StatusCode::NOT_FOUND);

        // The replay's data, uploaded when the API won't give it, waits for the worker.
        let demo = format!("{path}/demo");
        let (status, body) = post(&state, &demo, Some(&token), r#"{"match_info": {}}"#).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body["error"].as_str().unwrap().starts_with("Arquivo recusado"));
        let file = r#"{"source": "demo", "match_info": {"match_id": 145228309, "start_time": 0, "duration_s": 2038,
            "winning_team": 0, "players": [{"account_id": 1001, "team": 0, "hero_id": 1}, {"account_id": 1002, "team": 1, "hero_id": 2}]}}"#;
        let (status, body) = post(&state, &demo, Some(&token), file).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!((body["status"].as_str(), body["deadlock_match_id"].as_str()), (Some("pending"), Some("145228309")));
        assert_eq!(body["from_demo"], true);
        assert_eq!(post(&state, &demo, None, file).await.0, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn the_site_lock_asks_for_the_staff_password() {
        let mut state = test_state(FakeLink::default()).await;
        let mut config = (*state.config).clone();
        config.site_lock = Some("farinhagm:gordao".to_string());
        state.config = Arc::new(config);

        let (status, headers, _) = fetch(&state, site_request("/info.js").body(Body::empty()).unwrap()).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(headers["www-authenticate"].to_str().unwrap().starts_with("Basic"));
        let (status, _, _) = fetch(&state, Request::get("/site/info.js").body(Body::empty()).unwrap()).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let with_password = site_request("/info.js")
            .header("authorization", "Basic ZmFyaW5oYWdtOmdvcmRhbw==")
            .body(Body::empty())
            .unwrap();
        assert_eq!(fetch(&state, with_password).await.0, StatusCode::OK);
        // The admin page is not behind it.
        assert_eq!(get(&state, "/api/me", None).await.0, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn admins_unlock_the_site_and_lock_it_again() {
        let mut state = test_state(FakeLink {
            guilds: vec![111, 222],
            ..FakeLink::default()
        })
        .await;
        let camp = refresher_core::db::create_camp(&state.db, 111, 900, 24, 12).await.unwrap();
        let other = refresher_core::db::create_camp(&state.db, 222, 901, 24, 12).await.unwrap();
        let token = sign_in(&state, &[111, 222]).await;
        let path = format!("/api/camps/{}/site/lock", camp.id);
        let open = r#"{"locked": false}"#;

        let (status, body) = put(&state, &path, Some(&token), open).await;
        assert_eq!(status, StatusCode::CONFLICT, "nothing to unlock without SITE_LOCK");
        assert!(body["error"].as_str().unwrap().contains("SITE_LOCK"));

        let mut config = (*state.config).clone();
        config.site_lock = Some("farinhagm:gordao".to_string());
        state.config = Arc::new(config);
        let site = || site_request("/info.js").body(Body::empty()).unwrap();
        let (_, body) = get(&state, &format!("/api/camps/{}/site", camp.id), Some(&token)).await;
        assert_eq!((body["lock_configured"].as_bool(), body["locked"].as_bool()), (Some(true), Some(true)));
        assert_eq!(fetch(&state, site()).await.0, StatusCode::UNAUTHORIZED);

        assert_eq!(put(&state, &path, None, open).await.0, StatusCode::UNAUTHORIZED);
        let other_path = format!("/api/camps/{}/site/lock", other.id);
        assert_eq!(put(&state, &other_path, Some(&token), open).await.0, StatusCode::NOT_FOUND, "not the site's server");
        assert_eq!(put(&state, &path, Some(&token), "{}").await.0, StatusCode::BAD_REQUEST);

        let (status, body) = put(&state, &path, Some(&token), open).await;
        assert_eq!((status, body["locked"].as_bool()), (StatusCode::OK, Some(false)));
        assert_eq!(fetch(&state, site()).await.0, StatusCode::OK);
        let (status, _, _) = fetch(&state, Request::get("/site/info.js").body(Body::empty()).unwrap()).await;
        assert_eq!(status, StatusCode::OK);
        // Kept in the database: a restart keeps it open.
        let restarted = AppState { site_access: Default::default(), ..state.clone() };
        assert_eq!(fetch(&restarted, site()).await.0, StatusCode::OK);

        let (status, body) = put(&state, &path, Some(&token), r#"{"locked": true}"#).await;
        assert_eq!((status, body["locked"].as_bool()), (StatusCode::OK, Some(true)));
        assert_eq!(fetch(&state, site()).await.0, StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn manage_server_rule_matches_the_bot() {
        assert!(auth::can_manage(true, "0"));
        assert!(auth::can_manage(false, "32"));
        assert!(auth::can_manage(false, "8"));
        assert!(!auth::can_manage(false, "2048"));
        assert!(!auth::can_manage(false, "not a number"));
    }
}
