// translation/routes.rs
//
// The two routes to Claude: direct (the Anthropic API key) and OmniRoute (an
// Anthropic-compatible gateway with its own key and its own model name). The direct
// route is tried first; on a failure the request goes through OmniRoute (see
// `ClaudeTranslator::post`). Keys never leave the native side and are never logged.

use std::sync::Mutex;

use serde::Serialize;
use sqlx::SqlitePool;

use super::client::ClaudeTranslator;
use super::worker::TranslateError;

pub const OMNIROUTE_BASE_URL: &str = "https://oroute.sslab.om";
/// Used until the user picks one from the OmniRoute list.
pub const DEFAULT_OMNIROUTE_MODEL: &str = "cc/claude-opus-4-6";

/// The second route: its own URL, key and model.
#[derive(Clone)]
pub struct BackupRoute {
    pub base_url: String,
    pub api_key: String,
    pub model: String,
}

impl std::fmt::Debug for BackupRoute {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackupRoute").field("base_url", &self.base_url).field("model", &self.model).finish_non_exhaustive()
    }
}

/// Both saved routes (either may be missing).
#[derive(Clone, Default)]
pub struct ClaudeRoutes {
    pub direct_key: Option<String>,
    pub omniroute: Option<BackupRoute>,
}

impl ClaudeRoutes {
    pub fn is_empty(&self) -> bool {
        self.direct_key.is_none() && self.omniroute.is_none()
    }

    /// A client for `model` (the direct route's model): direct first with OmniRoute as its
    /// backup, or OmniRoute alone. None when no key is saved.
    pub fn client(&self, model: &str) -> Option<ClaudeTranslator> {
        match (&self.direct_key, &self.omniroute) {
            (Some(key), Some(omni)) => Some(ClaudeTranslator::new(key.clone(), model.to_string()).with_backup(omni.clone())),
            (Some(key), None) => Some(ClaudeTranslator::new(key.clone(), model.to_string())),
            (None, Some(omni)) => Some(ClaudeTranslator::with_base_url(omni.api_key.clone(), omni.model.clone(), omni.base_url.clone())),
            (None, None) => None,
        }
    }
}

fn clean(k: Option<String>) -> Option<String> {
    k.map(|k| k.trim().to_string()).filter(|k| !k.is_empty())
}

/// The saved routes.
pub async fn load_claude_routes(pool: &SqlitePool) -> Result<ClaudeRoutes, String> {
    let direct_key = clean(
        crate::database::repositories::setting::SettingsRepository::get_api_key(pool, "claude").await.ok().flatten(),
    );
    let row: Option<(Option<String>, Option<String>)> =
        sqlx::query_as("SELECT omniRouteApiKey, omniRouteModel FROM settings WHERE id = '1'")
            .fetch_optional(pool)
            .await
            .map_err(|e| e.to_string())?;
    let (key, model) = row.unwrap_or_default();
    let omniroute = clean(key).map(|api_key| BackupRoute {
        base_url: OMNIROUTE_BASE_URL.to_string(),
        api_key,
        model: clean(model).unwrap_or_else(|| DEFAULT_OMNIROUTE_MODEL.to_string()),
    });
    set_summary_backup(omniroute.clone());
    Ok(ClaudeRoutes { direct_key, omniroute })
}

/// OmniRoute for the meeting summary (its HTTP client has no database access): kept in
/// step with the saved settings by `load_claude_routes` and `save_omniroute`.
static SUMMARY_BACKUP: std::sync::RwLock<Option<BackupRoute>> = std::sync::RwLock::new(None);

fn set_summary_backup(b: Option<BackupRoute>) {
    if let Ok(mut g) = SUMMARY_BACKUP.write() {
        *g = b;
    }
}

pub fn summary_backup() -> Option<BackupRoute> {
    SUMMARY_BACKUP.read().ok().and_then(|g| g.clone())
}

/// The summary answered on the direct route (false) or through OmniRoute (true).
pub fn record_summary_route(omniroute: bool) {
    record_route(if omniroute { Route::OmniRoute } else { Route::Direct }, None);
}

/// A client for `model` from the saved routes, or the "no key" message.
pub async fn claude_client(pool: &SqlitePool, model: &str) -> Result<ClaudeTranslator, String> {
    load_claude_routes(pool).await?.client(model).ok_or_else(|| super::session::ERR_NO_API_KEY.to_string())
}

async fn ensure_settings_row(pool: &SqlitePool) -> Result<(), String> {
    sqlx::query(
        "INSERT INTO settings (id, provider, model, whisperModel) VALUES ('1', 'openai', 'gpt-4o-2024-11-20', 'large-v3') \
         ON CONFLICT(id) DO NOTHING",
    )
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// Saves the OmniRoute key (None: unchanged; blank: removed) and its model.
pub async fn save_omniroute(pool: &SqlitePool, key: Option<&str>, model: &str) -> Result<(), String> {
    ensure_settings_row(pool).await?;
    if let Some(key) = key {
        let key = key.trim();
        sqlx::query("UPDATE settings SET omniRouteApiKey = $1 WHERE id = '1'")
            .bind(if key.is_empty() { None } else { Some(key) })
            .execute(pool)
            .await
            .map_err(|e| e.to_string())?;
    }
    let model = model.trim();
    sqlx::query("UPDATE settings SET omniRouteModel = $1 WHERE id = '1'")
        .bind(if model.is_empty() { None } else { Some(model) })
        .execute(pool)
        .await
        .map_err(|e| e.to_string())?;
    load_claude_routes(pool).await?;
    Ok(())
}

// ------------------------------------------------------------ which route answered

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Route {
    Direct,
    OmniRoute,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RouteStatus {
    pub route: Route,
    /// Why the direct route was skipped (our own words), when OmniRoute answered.
    pub direct_failed: Option<String>,
    /// Milliseconds since the epoch.
    pub at: u64,
}

static LAST_ROUTE: Mutex<Option<RouteStatus>> = Mutex::new(None);

fn reason(e: &TranslateError) -> String {
    match e {
        TranslateError::Auth => "key rejected".into(),
        TranslateError::Forbidden => "no access to the model".into(),
        TranslateError::Rejected => "request rejected for the model".into(),
        TranslateError::UsageLimit { .. } => "usage limit reached".into(),
        TranslateError::Refusal => "refused".into(),
        TranslateError::Transient(_) | TranslateError::BadShape => "network or service busy".into(),
        TranslateError::Service(_) => "service error".into(),
    }
}

pub(crate) fn record_route(route: Route, direct_failed: Option<&TranslateError>) {
    let status = RouteStatus {
        route,
        direct_failed: direct_failed.map(reason),
        at: chrono::Utc::now().timestamp_millis().max(0) as u64,
    };
    if let Ok(mut g) = LAST_ROUTE.lock() {
        *g = Some(status);
    }
}

pub fn last_route() -> Option<RouteStatus> {
    LAST_ROUTE.lock().ok().and_then(|g| g.clone())
}

// ------------------------------------------------------------ commands

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeRoutesInfo {
    pub has_direct_key: bool,
    pub has_omniroute_key: bool,
    pub omniroute_model: String,
    pub last: Option<RouteStatus>,
}

#[tauri::command]
pub async fn get_claude_routes(state: tauri::State<'_, crate::state::AppState>) -> Result<ClaudeRoutesInfo, String> {
    let r = load_claude_routes(state.db_manager.pool()).await?;
    let model: Option<Option<String>> = sqlx::query_scalar("SELECT omniRouteModel FROM settings WHERE id = '1'")
        .fetch_optional(state.db_manager.pool())
        .await
        .map_err(|e| e.to_string())?;
    Ok(ClaudeRoutesInfo {
        has_direct_key: r.direct_key.is_some(),
        has_omniroute_key: r.omniroute.is_some(),
        omniroute_model: clean(model.flatten()).unwrap_or_else(|| DEFAULT_OMNIROUTE_MODEL.to_string()),
        last: last_route(),
    })
}

/// Saves the direct Anthropic key (blank removes it). Never read back.
#[tauri::command]
pub async fn save_direct_claude_key(state: tauri::State<'_, crate::state::AppState>, key: String) -> Result<(), String> {
    use crate::database::repositories::setting::SettingsRepository;
    let pool = state.db_manager.pool();
    if key.trim().is_empty() {
        SettingsRepository::delete_api_key(pool, "claude").await.map_err(|e| e.to_string())
    } else {
        SettingsRepository::save_api_key(pool, "claude", key.trim()).await.map_err(|e| e.to_string())
    }
}

/// Saves the OmniRoute key (`key` None keeps the saved one) and model.
#[tauri::command]
pub async fn save_omniroute_settings(
    state: tauri::State<'_, crate::state::AppState>,
    key: Option<String>,
    model: String,
) -> Result<(), String> {
    save_omniroute(state.db_manager.pool(), key.as_deref(), &model).await?;
    crate::audio::recording_commands::clear_live_provider_failure();
    Ok(())
}

/// The OmniRoute model ids (GET /v1/models with the saved key).
#[tauri::command]
pub async fn list_omniroute_models(state: tauri::State<'_, crate::state::AppState>) -> Result<Vec<String>, String> {
    let omni = load_claude_routes(state.db_manager.pool()).await?.omniroute.ok_or("Save the OmniRoute key first.")?;
    fetch_models(&omni.base_url, &omni.api_key).await
}

pub async fn fetch_models(base_url: &str, api_key: &str) -> Result<Vec<String>, String> {
    let http = reqwest::Client::builder().timeout(std::time::Duration::from_secs(10)).build().unwrap_or_default();
    let r = http
        .get(format!("{}/v1/models", base_url.trim_end_matches('/')))
        .bearer_auth(api_key)
        .send()
        .await
        .map_err(|_| "Could not reach OmniRoute.".to_string())?;
    if !r.status().is_success() {
        return Err(format!("OmniRoute refused the request (HTTP {}). Check the key.", r.status().as_u16()));
    }
    let v: serde_json::Value = r.json().await.map_err(|_| "OmniRoute sent an unreadable model list.".to_string())?;
    let mut ids: Vec<String> = v["data"]
        .as_array()
        .map(|a| a.iter().filter_map(|m| m["id"].as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    ids.sort();
    ids.dedup();
    Ok(ids)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteTest {
    /// None: no key saved for that route.
    pub direct: Option<String>,
    pub omniroute: Option<String>,
}

/// One tiny request on each route (each on its own, no fallback): "OK" or why it failed.
#[tauri::command]
pub async fn test_claude_routes(state: tauri::State<'_, crate::state::AppState>) -> Result<RouteTest, String> {
    let r = load_claude_routes(state.db_manager.pool()).await?;
    async fn one(c: ClaudeTranslator) -> String {
        match c.complete_text("Reply with OK.", "ping").await {
            Ok(_) => "OK".to_string(),
            Err(e) => format!("Failed: {}", reason(&e)),
        }
    }
    let direct = match r.direct_key {
        Some(k) => Some(one(ClaudeTranslator::new(k, "claude-haiku-5-5".into())).await),
        None => None,
    };
    let omniroute = match r.omniroute {
        Some(o) => Some(one(ClaudeTranslator::with_base_url(o.api_key, o.model, o.base_url)).await),
        None => None,
    };
    Ok(RouteTest { direct, omniroute })
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{body_partial_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn ok_reply() -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "content": [{ "type": "text", "text": "fine" }], "stop_reason": "end_turn"
        }))
    }

    async fn pool() -> SqlitePool {
        let pool = sqlx::sqlite::SqlitePoolOptions::new().max_connections(1).connect("sqlite::memory:").await.unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        pool
    }

    #[tokio::test]
    async fn omniroute_key_and_model_round_trip() {
        let pool = pool().await;
        assert!(load_claude_routes(&pool).await.unwrap().is_empty());
        save_omniroute(&pool, Some(" om-key "), "cc/claude-haiku").await.unwrap();
        let r = load_claude_routes(&pool).await.unwrap();
        let o = r.omniroute.clone().unwrap();
        assert_eq!((o.api_key.as_str(), o.model.as_str(), o.base_url.as_str()), ("om-key", "cc/claude-haiku", OMNIROUTE_BASE_URL));
        assert!(!format!("{o:?}").contains("om-key"));
        // Model only: the key stays.
        save_omniroute(&pool, None, "").await.unwrap();
        let o = load_claude_routes(&pool).await.unwrap().omniroute.unwrap();
        assert_eq!((o.api_key.as_str(), o.model.as_str()), ("om-key", DEFAULT_OMNIROUTE_MODEL));
        save_omniroute(&pool, Some(""), "x").await.unwrap();
        assert!(load_claude_routes(&pool).await.unwrap().omniroute.is_none());
    }

    #[tokio::test]
    async fn direct_failure_goes_through_omniroute_with_its_own_model_and_sticks_for_lasting_failures() {
        let direct = MockServer::start().await;
        let omni = MockServer::start().await;
        Mock::given(method("POST")).and(path("/v1/messages"))
            .respond_with(ResponseTemplate::new(400).set_body_json(serde_json::json!({
                "error": { "message": "You have reached your specified API usage limits. You will regain access on 2026-12-01" }
            })))
            .expect(1)
            .mount(&direct).await;
        Mock::given(method("POST")).and(path("/v1/messages"))
            .and(header("x-api-key", "om-key"))
            .and(body_partial_json(serde_json::json!({ "model": "cc/claude-haiku" })))
            .respond_with(ok_reply())
            .expect(2)
            .mount(&omni).await;
        let c = ClaudeTranslator::with_base_url("d-key".into(), "claude-opus-5-5".into(), direct.uri()).with_backup(BackupRoute {
            base_url: omni.uri(),
            api_key: "om-key".into(),
            model: "cc/claude-haiku".into(),
        });
        assert_eq!(c.complete_text("s", "u").await.unwrap(), "fine");
        let last = last_route().unwrap();
        assert_eq!(last.route, Route::OmniRoute);
        assert_eq!(last.direct_failed.as_deref(), Some("usage limit reached"));
        // The usage limit lasts: the next request goes to OmniRoute first (direct hit once).
        assert_eq!(c.complete_text("s", "u").await.unwrap(), "fine");
    }

    #[tokio::test]
    async fn backup_body_has_no_anthropic_only_parameters_and_both_failing_reports_the_direct_reason() {
        let direct = MockServer::start().await;
        let omni = MockServer::start().await;
        Mock::given(method("POST")).respond_with(ResponseTemplate::new(401)).mount(&direct).await;
        Mock::given(method("POST")).respond_with(ResponseTemplate::new(503)).mount(&omni).await;
        let c = ClaudeTranslator::with_base_url("d".into(), "claude-opus-5-5".into(), direct.uri()).with_backup(BackupRoute {
            base_url: omni.uri(),
            api_key: "o".into(),
            model: "m".into(),
        });
        assert_eq!(c.complete_text("s", "u").await, Err(TranslateError::Auth));
        let sent: serde_json::Value = omni.received_requests().await.unwrap()[0].body_json().unwrap();
        assert!(sent.get("fallbacks").is_none() && sent.get("output_config").is_none(), "{sent}");
        let to_direct: serde_json::Value = direct.received_requests().await.unwrap()[0].body_json().unwrap();
        assert_eq!(to_direct["output_config"]["effort"], "low");
    }

    #[tokio::test]
    async fn only_one_key_means_one_route() {
        let routes = ClaudeRoutes {
            direct_key: None,
            omniroute: Some(BackupRoute { base_url: "http://x".into(), api_key: "k".into(), model: "om-model".into() }),
        };
        let dbg = format!("{:?}", routes.client("claude-opus-5-5").unwrap());
        assert!(dbg.contains("om-model") && dbg.contains("http://x"), "{dbg}");
        assert!(ClaudeRoutes::default().client("m").is_none());
    }

    #[tokio::test]
    async fn models_are_listed_with_a_bearer_key() {
        let server = MockServer::start().await;
        Mock::given(method("GET")).and(path("/v1/models")).and(header("authorization", "Bearer om-key"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{ "id": "cc/claude-opus-4-6" }, { "id": "glm/glm-5.2" }, { "id": "cc/claude-opus-4-6" }]
            })))
            .mount(&server).await;
        assert_eq!(fetch_models(&server.uri(), "om-key").await.unwrap(), vec!["cc/claude-opus-4-6", "glm/glm-5.2"]);
        assert!(fetch_models(&server.uri(), "bad").await.is_err());
    }
}
