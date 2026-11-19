//! Persisted widget settings (transcript_settings row id '1').
//!
//! Position (`widgetX`/`widgetY`) and width are logical points, written by Rust
//! when the widget is hidden or closed. A save without geometry keeps the
//! stored geometry, so the Settings switch never wipes the position.

use serde::{Deserialize, Serialize};
use sqlx::{Row, SqlitePool};

pub const DEFAULT_WIDTH: f64 = 360.0;
pub const MIN_WIDTH: f64 = 280.0;
pub const MAX_WIDTH: f64 = 720.0;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WidgetSettings {
    pub widget_enabled: bool,
    pub widget_show_translation: bool,
    #[serde(default)]
    pub widget_x: Option<f64>,
    #[serde(default)]
    pub widget_y: Option<f64>,
    #[serde(default)]
    pub widget_width: Option<f64>,
}

impl WidgetSettings {
    pub fn defaults() -> Self {
        Self {
            widget_enabled: true,
            widget_show_translation: true,
            widget_x: None,
            widget_y: None,
            widget_width: None,
        }
    }

    /// Width to open with: the saved width clamped to 280–720, else 360.
    pub fn effective_width(&self) -> f64 {
        match self.widget_width {
            Some(w) if w.is_finite() => w.clamp(MIN_WIDTH, MAX_WIDTH),
            _ => DEFAULT_WIDTH,
        }
    }
}

pub async fn load_widget_settings(pool: &SqlitePool) -> Result<WidgetSettings, String> {
    let row = sqlx::query(
        "SELECT widgetEnabled, widgetShowTranslation, widgetX, widgetY, widgetWidth \
         FROM transcript_settings WHERE id = '1'",
    )
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;

    let Some(row) = row else {
        return Ok(WidgetSettings::defaults());
    };
    Ok(WidgetSettings {
        widget_enabled: row.try_get::<i64, _>("widgetEnabled").map_err(|e| e.to_string())? != 0,
        widget_show_translation: row
            .try_get::<i64, _>("widgetShowTranslation")
            .map_err(|e| e.to_string())?
            != 0,
        widget_x: row.try_get("widgetX").map_err(|e| e.to_string())?,
        widget_y: row.try_get("widgetY").map_err(|e| e.to_string())?,
        widget_width: row.try_get("widgetWidth").map_err(|e| e.to_string())?,
    })
}

/// Saves the flags; geometry fields that are `None` keep their stored value.
pub async fn save_widget_settings(pool: &SqlitePool, s: &WidgetSettings) -> Result<(), String> {
    // Legacy provider/model columns are NOT NULL: set on first insert, untouched on update.
    sqlx::query(
        r#"
        INSERT INTO transcript_settings
            (id, provider, model, widgetEnabled, widgetShowTranslation, widgetX, widgetY, widgetWidth)
        VALUES ('1', $1, $2, $3, $4, $5, $6, $7)
        ON CONFLICT(id) DO UPDATE SET
            widgetEnabled = excluded.widgetEnabled,
            widgetShowTranslation = excluded.widgetShowTranslation,
            widgetX = COALESCE(excluded.widgetX, widgetX),
            widgetY = COALESCE(excluded.widgetY, widgetY),
            widgetWidth = COALESCE(excluded.widgetWidth, widgetWidth)
        "#,
    )
    .bind(crate::audio::transcription::engine_selection::PROVIDER_PARAKEET)
    .bind(crate::config::DEFAULT_PARAKEET_MODEL)
    .bind(s.widget_enabled as i64)
    .bind(s.widget_show_translation as i64)
    .bind(s.widget_x.filter(|v| v.is_finite()))
    .bind(s.widget_y.filter(|v| v.is_finite()))
    .bind(s.widget_width.filter(|v| v.is_finite()))
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// Remembers where the user left the widget; leaves the flags untouched.
pub async fn save_widget_geometry(pool: &SqlitePool, x: f64, y: f64, width: f64) -> Result<(), String> {
    if !(x.is_finite() && y.is_finite() && width.is_finite()) {
        return Ok(());
    }
    let updated = sqlx::query(
        "UPDATE transcript_settings SET widgetX = $1, widgetY = $2, widgetWidth = $3 WHERE id = '1'",
    )
    .bind(x)
    .bind(y)
    .bind(width)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    if updated.rows_affected() > 0 {
        return Ok(());
    }
    let s = WidgetSettings {
        widget_x: Some(x),
        widget_y: Some(y),
        widget_width: Some(width),
        ..WidgetSettings::defaults()
    };
    save_widget_settings(pool, &s).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    async fn pool() -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        pool
    }

    #[tokio::test]
    async fn settings_defaults_and_round_trip() {
        let pool = pool().await;
        let d = WidgetSettings::defaults();
        assert!(d.widget_enabled && d.widget_show_translation);
        assert_eq!((d.widget_x, d.widget_y, d.widget_width), (None, None, None));
        assert_eq!(d.effective_width(), DEFAULT_WIDTH);
        // No row yet.
        assert_eq!(load_widget_settings(&pool).await.unwrap(), d);

        // An existing row (other settings saved first) gets the column defaults.
        crate::database::repositories::setting::SettingsRepository::save_transcript_config(
            &pool, "parakeet", "m",
        )
        .await
        .unwrap();
        assert_eq!(load_widget_settings(&pool).await.unwrap(), d);

        let s = WidgetSettings {
            widget_enabled: false,
            widget_show_translation: false,
            widget_x: Some(1200.5),
            widget_y: Some(-40.0),
            widget_width: Some(500.0),
        };
        save_widget_settings(&pool, &s).await.unwrap();
        assert_eq!(load_widget_settings(&pool).await.unwrap(), s);

        // Flags only (the Settings switch): geometry is kept.
        let flags = WidgetSettings { widget_enabled: true, ..WidgetSettings::defaults() };
        save_widget_settings(&pool, &flags).await.unwrap();
        let loaded = load_widget_settings(&pool).await.unwrap();
        assert!(loaded.widget_enabled && loaded.widget_show_translation);
        assert_eq!(loaded.widget_x, Some(1200.5));
        assert_eq!(loaded.widget_y, Some(-40.0));
        assert_eq!(loaded.widget_width, Some(500.0));

        // Width is clamped when used.
        let wide = WidgetSettings { widget_width: Some(5000.0), ..loaded.clone() };
        assert_eq!(wide.effective_width(), MAX_WIDTH);
        let narrow = WidgetSettings { widget_width: Some(10.0), ..loaded };
        assert_eq!(narrow.effective_width(), MIN_WIDTH);
    }

    #[test]
    fn wire_format_is_camel_case() {
        let v = serde_json::to_value(WidgetSettings::defaults()).unwrap();
        assert_eq!(v["widgetEnabled"], true);
        assert_eq!(v["widgetShowTranslation"], true);
        assert_eq!(v["widgetX"], serde_json::Value::Null);
        // The Settings switch may send only the flags.
        let s: WidgetSettings =
            serde_json::from_str(r#"{"widgetEnabled":false,"widgetShowTranslation":true}"#).unwrap();
        assert!(!s.widget_enabled && s.widget_x.is_none());
    }

    #[tokio::test]
    async fn geometry_save_keeps_flags() {
        let pool = pool().await;
        // No row yet: created with default flags.
        save_widget_geometry(&pool, 10.0, 20.0, 400.0).await.unwrap();
        let loaded = load_widget_settings(&pool).await.unwrap();
        assert!(loaded.widget_enabled && loaded.widget_show_translation);
        assert_eq!((loaded.widget_x, loaded.widget_y, loaded.widget_width), (Some(10.0), Some(20.0), Some(400.0)));

        let flags = WidgetSettings { widget_show_translation: false, ..WidgetSettings::defaults() };
        save_widget_settings(&pool, &flags).await.unwrap();
        save_widget_geometry(&pool, -5.0, 30.0, 300.0).await.unwrap();
        let loaded = load_widget_settings(&pool).await.unwrap();
        assert!(!loaded.widget_show_translation);
        assert_eq!((loaded.widget_x, loaded.widget_y, loaded.widget_width), (Some(-5.0), Some(30.0), Some(300.0)));
    }
}
