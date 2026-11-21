// audio/transcription/engine.rs
//
// TranscriptionEngine enum and model initialization/validation logic.

use super::engine_selection::{
    EngineSelection, PROVIDER_LOCAL_WHISPER, PROVIDER_PARAKEET,
};
use super::provider::TranscriptionProvider;
use log::{info, warn};
use std::sync::Arc;
use tauri::{AppHandle, Manager, Runtime};

// ============================================================================
// TRANSCRIPTION ENGINE ENUM
// ============================================================================

// Transcription engine abstraction to support multiple providers
// Clone is cheap: every variant holds an Arc.
#[derive(Clone)]
pub enum TranscriptionEngine {
    Whisper(Arc<crate::whisper_engine::WhisperEngine>),  // Direct access (backward compat)
    Parakeet(Arc<crate::parakeet_engine::ParakeetEngine>), // Direct access (backward compat)
    Provider(Arc<dyn TranscriptionProvider>),  // Trait-based (preferred for new code)
}

impl TranscriptionEngine {
    /// Check if the engine has a model loaded
    pub async fn is_model_loaded(&self) -> bool {
        match self {
            Self::Whisper(engine) => engine.is_model_loaded().await,
            Self::Parakeet(engine) => engine.is_model_loaded().await,
            Self::Provider(provider) => provider.is_model_loaded().await,
        }
    }

    /// Get the current model name
    pub async fn get_current_model(&self) -> Option<String> {
        match self {
            Self::Whisper(engine) => engine.get_current_model().await,
            Self::Parakeet(engine) => engine.get_current_model().await,
            Self::Provider(provider) => provider.get_current_model().await,
        }
    }

    /// Release the engine's connections (cloud sessions); local engines keep
    /// their cached models. Non-blocking.
    pub fn shutdown(&self) {
        if let Self::Provider(provider) = self {
            provider.shutdown();
        }
    }

    /// The Scribe live session, when this engine streams live partials.
    pub fn live_stream(&self) -> Option<super::cloud::elevenlabs::ScribeLiveSession> {
        match self {
            Self::Provider(provider) => provider.live_stream(),
            _ => None,
        }
    }

    /// True when both handles point at the same engine instance.
    pub fn same_as(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Whisper(a), Self::Whisper(b)) => Arc::ptr_eq(a, b),
            (Self::Parakeet(a), Self::Parakeet(b)) => Arc::ptr_eq(a, b),
            (Self::Provider(a), Self::Provider(b)) => {
                Arc::as_ptr(a) as *const () == Arc::as_ptr(b) as *const ()
            }
            _ => false,
        }
    }

    /// Get the provider name for logging
    pub fn provider_name(&self) -> &str {
        match self {
            Self::Whisper(_) => "Whisper (direct)",
            Self::Parakeet(_) => "Parakeet (direct)",
            Self::Provider(provider) => provider.provider_name(),
        }
    }
}

// ============================================================================
// MODEL VALIDATION AND INITIALIZATION
// ============================================================================

/// Cloud readiness gate, in order: key present, then consent present.
/// Pure so it is unit-testable; returns the key to build the provider with.
pub(crate) fn check_cloud_ready(
    selection: &EngineSelection,
    api_key: Option<String>,
    consent: bool,
) -> Result<String, String> {
    let key = api_key
        .map(|k| k.trim().to_string())
        .filter(|k| !k.is_empty())
        .ok_or_else(|| {
            format!(
                "No API key is set for {}. Add one in the transcription settings.",
                selection.provider
            )
        })?;
    if !consent {
        return Err(format!(
            "Cloud transcription with {} needs your consent before audio is sent to it.",
            selection.provider
        ));
    }
    Ok(key)
}

/// Read the stored key and consent for a cloud selection and run the gate.
/// Returns the key and, for the custom endpoint, its saved base URL.
async fn load_cloud_credentials<R: Runtime>(
    app: &AppHandle<R>,
    selection: &EngineSelection,
) -> Result<(String, Option<String>), String> {
    let state = app
        .try_state::<crate::state::AppState>()
        .ok_or("App state not available")?;
    let pool = state.db_manager.pool();
    let api_key = crate::database::repositories::setting::SettingsRepository::get_transcript_api_key(
        pool,
        super::cloud::key_store_id(&selection.provider),
    )
    .await
    .map_err(|e| format!("Failed to read API key: {}", e))?;
    let settings = super::engine_selection::load_engine_settings(pool).await?;
    let consent = settings
        .cloud_consent
        .get(&selection.provider)
        .copied()
        .unwrap_or(false);
    let key = check_cloud_ready(selection, api_key, consent)?;
    let base_url = if selection.provider == super::cloud::custom::PROVIDER_ID {
        Some(super::cloud::commands::load_custom_stt(pool).await.map_err(|e| {
            format!("{e}. Add it in the transcription settings.")
        })?.0)
    } else {
        None
    };
    Ok((key, base_url))
}

/// Check that `selection` can start: valid, and for cloud providers a stored
/// key plus the user's consent. Local model readiness is checked strictly by
/// `init_engine_for` when the engine is loaded.
pub async fn validate_selection_ready<R: Runtime>(
    app: &AppHandle<R>,
    selection: &EngineSelection,
) -> Result<(), String> {
    selection.validate()?;
    if selection.is_cloud() {
        load_cloud_credentials(app, selection).await?;
    }
    Ok(())
}

/// Get or initialize the appropriate transcription engine based on provider configuration
pub async fn get_or_init_transcription_engine<R: Runtime>(
    app: &AppHandle<R>,
) -> Result<TranscriptionEngine, String> {
    // Get provider configuration from API
    let config = match crate::api::api::api_get_transcript_config(
        app.clone(),
        app.clone().state(),
        None,
    )
    .await
    {
        Ok(Some(config)) => {
            info!(
                "📝 Transcript config - provider: {}, model: {}",
                config.provider, config.model
            );
            config
        }
        Ok(None) => {
            info!("📝 No transcript config found, defaulting to parakeet");
            crate::api::api::TranscriptConfig {
                provider: "parakeet".to_string(),
                model: crate::config::DEFAULT_PARAKEET_MODEL.to_string(),
                api_key: None,
                has_api_key: false,
            }
        }
        Err(e) => {
            warn!("⚠️ Failed to get transcript config: {}, defaulting to parakeet", e);
            crate::api::api::TranscriptConfig {
                provider: "parakeet".to_string(),
                model: crate::config::DEFAULT_PARAKEET_MODEL.to_string(),
                api_key: None,
                has_api_key: false,
            }
        }
    };

    // Initialize the appropriate engine based on provider
    match config.provider.as_str() {
        "parakeet" => {
            info!("🦜 Initializing Parakeet transcription engine");

            // Get Parakeet engine
            let engine = {
                let guard = crate::parakeet_engine::commands::PARAKEET_ENGINE
                    .lock()
                    .unwrap();
                guard.as_ref().cloned()
            };

            match engine {
                Some(engine) => {
                    // Check if model is loaded
                    if engine.is_model_loaded().await {
                        let model_name = engine.get_current_model().await
                            .unwrap_or_else(|| "unknown".to_string());
                        info!("✅ Parakeet model '{}' already loaded", model_name);
                        Ok(TranscriptionEngine::Parakeet(engine))
                    } else {
                        Err("Parakeet engine initialized but no model loaded. This should not happen after validation.".to_string())
                    }
                }
                None => {
                    Err("Parakeet engine not initialized. This should not happen after validation.".to_string())
                }
            }
        }
        "localWhisper" | _ => {
            info!("🎤 Initializing Whisper transcription engine");
            let whisper_engine = get_or_init_whisper(app).await?;
            Ok(TranscriptionEngine::Whisper(whisper_engine))
        }
    }
}

/// Get or initialize transcription engine using API configuration
/// Returns Whisper engine if provider is localWhisper, otherwise returns error for non-Whisper providers
pub async fn get_or_init_whisper<R: Runtime>(
    app: &AppHandle<R>,
) -> Result<Arc<crate::whisper_engine::WhisperEngine>, String> {
    // Check if engine already exists and has a model loaded
    let existing_engine = {
        let engine_guard = crate::whisper_engine::commands::WHISPER_ENGINE
            .lock()
            .unwrap();
        engine_guard.as_ref().cloned()
    };

    if let Some(engine) = existing_engine {
        // Check if a model is already loaded
        if engine.is_model_loaded().await {
            let current_model = engine
                .get_current_model()
                .await
                .unwrap_or_else(|| "unknown".to_string());

            // NEW: Check if loaded model matches saved config
            let configured_model = match crate::api::api::api_get_transcript_config(
                app.clone(),
                app.clone().state(),
                None,
            )
            .await
            {
                Ok(Some(config)) => {
                    info!(
                        "📝 Saved transcript config - provider: {}, model: {}",
                        config.provider, config.model
                    );
                    if config.provider == "localWhisper" && !config.model.is_empty() {
                        Some(config.model)
                    } else {
                        None
                    }
                }
                Ok(None) => {
                    info!("📝 No transcript config found in database");
                    None
                }
                Err(e) => {
                    warn!("⚠️ Failed to get transcript config: {}", e);
                    None
                }
            };

            // If loaded model matches config, reuse it
            if let Some(ref expected_model) = configured_model {
                if current_model == *expected_model {
                    info!(
                        "✅ Loaded model '{}' matches saved config, reusing",
                        current_model
                    );
                    return Ok(engine);
                } else {
                    info!(
                        "🔄 Loaded model '{}' doesn't match saved config '{}', reloading correct model...",
                        current_model, expected_model
                    );
                    // Unload the incorrect model
                    engine.unload_model().await;
                    info!("📉 Unloaded incorrect model '{}'", current_model);
                    // Continue to model loading logic below
                }
            } else {
                // No specific config saved, accept currently loaded model
                info!(
                    "✅ No specific model configured, using currently loaded model: '{}'",
                    current_model
                );
                return Ok(engine);
            }
        } else {
            info!("🔄 Whisper engine exists but no model loaded, will load model from config");
        }
    }

    // Initialize new engine if needed
    info!("Initializing Whisper engine");

    // First ensure the engine is initialized
    if let Err(e) = crate::whisper_engine::commands::whisper_init().await {
        return Err(format!("Failed to initialize Whisper engine: {}", e));
    }

    // Get the engine reference
    let engine = {
        let engine_guard = crate::whisper_engine::commands::WHISPER_ENGINE
            .lock()
            .unwrap();
        engine_guard
            .as_ref()
            .cloned()
            .ok_or("Failed to get initialized engine")?
    };

    // Get model configuration from API
    let model_to_load =
        match crate::api::api::api_get_transcript_config(app.clone(), app.clone().state(), None)
            .await
        {
            Ok(Some(config)) => {
                info!(
                    "Got transcript config from API - provider: {}, model: {}",
                    config.provider, config.model
                );
                if config.provider == "localWhisper" {
                    info!("Using model from API config: {}", config.model);
                    config.model
                } else {
                    // Non-Whisper provider (e.g., parakeet) - this function shouldn't be called
                    return Err(format!(
                        "Cannot initialize Whisper engine: Config uses '{}' provider. This is a bug in the transcription task initialization.",
                        config.provider
                    ));
                }
            }
            Ok(None) => {
                info!("No transcript config found in API, falling back to 'small'");
                "small".to_string()
            }
            Err(e) => {
                warn!(
                    "Failed to get transcript config from API: {}, falling back to 'small'",
                    e
                );
                "small".to_string()
            }
        };

    info!("Selected model to load: {}", model_to_load);
    load_whisper_model(&engine, &model_to_load).await?;
    Ok(engine)
}

/// Discover models and load `model_to_load` into the Whisper engine, falling
/// back to the first available model when it is not found.
async fn load_whisper_model(
    engine: &Arc<crate::whisper_engine::WhisperEngine>,
    model_to_load: &str,
) -> Result<(), String> {

    // Discover available models to check if the desired model is downloaded
    let models = engine
        .discover_models()
        .await
        .map_err(|e| format!("Failed to discover models: {}", e))?;

    info!("Discovered {} models", models.len());
    for model in &models {
        info!(
            "Model: {} - Status: {:?} - Path: {}",
            model.name,
            model.status,
            model.path.display()
        );
    }

    // Check if the desired model is available
    let model_info = models.iter().find(|model| model.name == model_to_load);

    if model_info.is_none() {
        info!(
            "Model '{}' not found in discovered models. Available models: {:?}",
            model_to_load,
            models.iter().map(|m| &m.name).collect::<Vec<_>>()
        );
    }

    match model_info {
        Some(model) => {
            match model.status {
                crate::whisper_engine::ModelStatus::Available => {
                    info!("Loading model: {}", model_to_load);
                    engine
                        .load_model(model_to_load)
                        .await
                        .map_err(|e| format!("Failed to load model '{}': {}", model_to_load, e))?;
                    info!("✅ Model '{}' loaded successfully", model_to_load);
                }
                crate::whisper_engine::ModelStatus::Missing => {
                    return Err(format!(
                        "Model '{}' is not downloaded. Please download it first from the settings.",
                        model_to_load
                    ));
                }
                crate::whisper_engine::ModelStatus::Downloading { progress } => {
                    return Err(format!("Model '{}' is currently downloading ({}%). Please wait for it to complete.", model_to_load, progress));
                }
                crate::whisper_engine::ModelStatus::Error(ref err) => {
                    return Err(format!("Model '{}' has an error: {}. Please check the model or try downloading it again.", model_to_load, err));
                }
                crate::whisper_engine::ModelStatus::Corrupted { .. } => {
                    return Err(format!("Model '{}' is corrupted. Please delete it and download again from the settings.", model_to_load));
                }
            }
        }
        None => {
            // Check if we have any available models and try to load the first one
            let available_models: Vec<_> = models
                .iter()
                .filter(|m| matches!(m.status, crate::whisper_engine::ModelStatus::Available))
                .collect();

            if let Some(fallback_model) = available_models.first() {
                warn!(
                    "Model '{}' not found, falling back to available model: '{}'",
                    model_to_load, fallback_model.name
                );
                engine.load_model(&fallback_model.name).await.map_err(|e| {
                    format!(
                        "Failed to load fallback model '{}': {}",
                        fallback_model.name, e
                    )
                })?;
                info!(
                    "✅ Fallback model '{}' loaded successfully",
                    fallback_model.name
                );
            } else {
                return Err(format!("Model '{}' is not supported and no other models are available. Please download a model from the settings.", model_to_load));
            }
        }
    }

    Ok(())
}

/// Initialised local engines keyed by (provider, model). Language is not part
/// of the key: the same loaded model serves every language hint.
#[derive(Default)]
pub(crate) struct LocalEngineCache {
    entries: std::collections::HashMap<(String, String), TranscriptionEngine>,
}

impl LocalEngineCache {
    pub(crate) fn key(selection: &EngineSelection) -> (String, String) {
        (selection.provider.clone(), selection.model.clone())
    }

    pub(crate) fn insert(&mut self, selection: &EngineSelection, engine: TranscriptionEngine) {
        self.entries.insert(Self::key(selection), engine);
    }

    fn get(&self, selection: &EngineSelection) -> Option<TranscriptionEngine> {
        self.entries.get(&Self::key(selection)).cloned()
    }

    fn evict(&mut self, selection: &EngineSelection) {
        self.entries.remove(&Self::key(selection));
    }
}

static LOCAL_ENGINE_CACHE: std::sync::LazyLock<std::sync::Mutex<LocalEngineCache>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(LocalEngineCache::default()));

/// Cached engine for `selection` if it still has exactly that model loaded.
/// Stale entries (the shared engine was reloaded with another model) are
/// evicted. The std mutex is never held across an await.
pub(crate) async fn lookup_cached_engine(
    cache: &std::sync::Mutex<LocalEngineCache>,
    selection: &EngineSelection,
) -> Option<TranscriptionEngine> {
    let candidate = cache.lock().unwrap_or_else(|e| e.into_inner()).get(selection)?;
    let loaded = candidate.is_model_loaded().await
        && candidate.get_current_model().await.as_deref() == Some(selection.model.as_str());
    if loaded {
        Some(candidate)
    } else {
        cache.lock().unwrap_or_else(|e| e.into_inner()).evict(selection);
        None
    }
}

/// Strict readiness check for an explicitly selected Whisper model: no
/// fallback to another model; the error names the requested model.
pub(crate) fn check_whisper_model_ready(
    model: &str,
    status: Option<&crate::whisper_engine::ModelStatus>,
) -> Result<(), String> {
    use crate::whisper_engine::ModelStatus;
    match status {
        Some(ModelStatus::Available) => Ok(()),
        None | Some(ModelStatus::Missing) => Err(format!(
            "Whisper model '{}' is not downloaded. Please download it first from the settings.",
            model
        )),
        Some(ModelStatus::Downloading { progress }) => Err(format!(
            "Whisper model '{}' is currently downloading ({}%). Please wait for it to complete.",
            model, progress
        )),
        Some(ModelStatus::Error(err)) => Err(format!(
            "Whisper model '{}' has an error: {}. Please try downloading it again.",
            model, err
        )),
        Some(ModelStatus::Corrupted { .. }) => Err(format!(
            "Whisper model '{}' is corrupted. Please delete it and download again from the settings.",
            model
        )),
    }
}

/// Initialise (or reuse) the engine for an explicit per-session selection.
/// Unlike `get_or_init_transcription_engine`, this ignores the global
/// transcript config. Local engines are cached by (provider, model), so
/// re-enabling or re-selecting the same engine does not reload the model.
/// Cloud providers are built per call (cheap, nothing to load) after the key
/// and consent gate; they are not cached.
pub async fn init_engine_for<R: Runtime>(
    app: &AppHandle<R>,
    selection: &EngineSelection,
) -> Result<TranscriptionEngine, String> {
    selection.validate()?;
    if selection.is_cloud() {
        let (api_key, base_url) = load_cloud_credentials(app, selection).await?;
        // Consent was just verified from the stored settings.
        let provider =
            super::cloud::CloudProvider::from_selection_with_base(selection, api_key, true, base_url)?;
        // ElevenLabs: the glossary (global + the recording's) as Scribe keyterms.
        if provider.is_elevenlabs() {
            if let Some(state) = app.try_state::<crate::state::AppState>() {
                provider.set_keyterms(crate::translation::enhancement::current_keyterms(state.db_manager.pool()).await);
            }
        }
        return Ok(TranscriptionEngine::Provider(Arc::new(provider)));
    }
    if let Some(engine) = lookup_cached_engine(&LOCAL_ENGINE_CACHE, selection).await {
        return Ok(engine);
    }

    let engine = match selection.provider.as_str() {
        PROVIDER_PARAKEET => {
            crate::parakeet_engine::commands::parakeet_init().await?;
            let engine = {
                let guard = crate::parakeet_engine::commands::PARAKEET_ENGINE
                    .lock()
                    .unwrap();
                guard.as_ref().cloned()
            }
            .ok_or("Parakeet engine not initialized")?;

            let current = engine.get_current_model().await;
            if !(engine.is_model_loaded().await && current.as_deref() == Some(selection.model.as_str())) {
                engine
                    .discover_models()
                    .await
                    .map_err(|e| format!("Failed to discover Parakeet models: {}", e))?;
                // load_model errors when the model is not available; no fallback.
                engine.load_model(&selection.model).await.map_err(|e| {
                    format!("Failed to load Parakeet model '{}': {}", selection.model, e)
                })?;
                info!("Parakeet model '{}' ready for live transcription", selection.model);
            }
            TranscriptionEngine::Parakeet(engine)
        }
        PROVIDER_LOCAL_WHISPER => {
            crate::whisper_engine::commands::whisper_init()
                .await
                .map_err(|e| format!("Failed to initialize Whisper engine: {}", e))?;
            let engine = {
                let guard = crate::whisper_engine::commands::WHISPER_ENGINE
                    .lock()
                    .unwrap();
                guard.as_ref().cloned()
            }
            .ok_or("Failed to get initialized engine")?;

            let current = engine.get_current_model().await;
            if !(engine.is_model_loaded().await && current.as_deref() == Some(selection.model.as_str())) {
                let models = engine
                    .discover_models()
                    .await
                    .map_err(|e| format!("Failed to discover models: {}", e))?;
                let status = models
                    .iter()
                    .find(|m| m.name == selection.model)
                    .map(|m| &m.status);
                check_whisper_model_ready(&selection.model, status)?;
                if engine.is_model_loaded().await {
                    engine.unload_model().await;
                }
                engine.load_model(&selection.model).await.map_err(|e| {
                    format!("Failed to load Whisper model '{}': {}", selection.model, e)
                })?;
                info!("Whisper model '{}' ready for live transcription", selection.model);
            }
            TranscriptionEngine::Whisper(engine)
        }
        other => return Err(format!("Unsupported live transcription provider: {}", other)),
    };

    LOCAL_ENGINE_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(selection, engine.clone());
    Ok(engine)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::transcription::engine_selection::TranscriptLanguage;
    use crate::audio::transcription::live_slot::test_support::FakeProvider;
    use crate::whisper_engine::ModelStatus;
    use std::sync::Mutex;

    fn local(provider: &str, model: &str, language: TranscriptLanguage) -> EngineSelection {
        EngineSelection { provider: provider.to_string(), model: model.to_string(), language }
    }

    fn fake_engine(loaded_model: &'static str) -> TranscriptionEngine {
        TranscriptionEngine::Provider(Arc::new(FakeProvider::new(loaded_model)))
    }

    #[test]
    fn cache_key_is_provider_and_model_only() {
        let a = local(PROVIDER_LOCAL_WHISPER, "small", TranscriptLanguage::Ar);
        let b = local(PROVIDER_LOCAL_WHISPER, "small", TranscriptLanguage::En);
        let c = local(PROVIDER_LOCAL_WHISPER, "large-v3", TranscriptLanguage::Ar);
        let d = local(PROVIDER_PARAKEET, "small", TranscriptLanguage::En);
        assert_eq!(LocalEngineCache::key(&a), LocalEngineCache::key(&b));
        assert_ne!(LocalEngineCache::key(&a), LocalEngineCache::key(&c));
        assert_ne!(LocalEngineCache::key(&a), LocalEngineCache::key(&d));
    }

    #[tokio::test]
    async fn cache_reuses_same_selection_and_misses_other_models() {
        let cache = Mutex::new(LocalEngineCache::default());
        let sel = local(PROVIDER_LOCAL_WHISPER, "fake-small", TranscriptLanguage::Ar);
        assert!(lookup_cached_engine(&cache, &sel).await.is_none());
        cache.lock().unwrap().insert(&sel, fake_engine("fake-small"));

        // Re-enabling, or re-selecting with another language, reuses the engine.
        let again = local(PROVIDER_LOCAL_WHISPER, "fake-small", TranscriptLanguage::ArEn);
        assert!(lookup_cached_engine(&cache, &again).await.is_some());
        let other = local(PROVIDER_LOCAL_WHISPER, "fake-large", TranscriptLanguage::Ar);
        assert!(lookup_cached_engine(&cache, &other).await.is_none());
    }

    #[tokio::test]
    async fn cache_evicts_entry_whose_engine_now_holds_another_model() {
        let cache = Mutex::new(LocalEngineCache::default());
        let sel = local(PROVIDER_LOCAL_WHISPER, "fake-small", TranscriptLanguage::En);
        // The shared engine was since reloaded with a different model elsewhere.
        cache.lock().unwrap().insert(&sel, fake_engine("fake-large"));
        assert!(lookup_cached_engine(&cache, &sel).await.is_none());
        assert!(cache.lock().unwrap().entries.is_empty());
    }

    #[test]
    fn cloud_gate_requires_key_then_consent() {
        let sel = local("deepgram", "nova-3", TranscriptLanguage::ArEn);
        assert!(check_cloud_ready(&sel, None, true).unwrap_err().contains("API key"));
        assert!(check_cloud_ready(&sel, Some("  ".into()), true).unwrap_err().contains("API key"));
        // Key missing wins over missing consent (key is the first thing to fix).
        assert!(check_cloud_ready(&sel, None, false).unwrap_err().contains("API key"));
        let err = check_cloud_ready(&sel, Some("k".into()), false).unwrap_err();
        assert!(err.contains("consent"), "{err}");
        assert_eq!(check_cloud_ready(&sel, Some(" k ".into()), true).unwrap(), "k");
    }

    #[test]
    fn whisper_model_must_be_downloaded_no_silent_fallback() {
        assert!(check_whisper_model_ready("small", Some(&ModelStatus::Available)).is_ok());
        for status in [
            None,
            Some(ModelStatus::Missing),
            Some(ModelStatus::Downloading { progress: 40 }),
            Some(ModelStatus::Error("bad".into())),
            Some(ModelStatus::Corrupted { file_size: 1, expected_min_size: 2 }),
        ] {
            let err = check_whisper_model_ready("large-v3", status.as_ref()).unwrap_err();
            assert!(err.contains("large-v3"), "error must name the model: {}", err);
        }
    }
}
