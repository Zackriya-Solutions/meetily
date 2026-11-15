//! Persisted Google Meet detection settings (transcript_settings row id '1').

use serde::{Deserialize, Serialize};
use sqlx::{Row, SqlitePool};

use super::Mode;

pub const MODE_AUTOMATIC: &str = "automatic";
pub const MODE_ASK: &str = "ask";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MeetDetectSettings {
    pub meet_detect_enabled: bool,
    /// "automatic" | "ask"
    pub meet_detect_mode: String,
    pub meet_auto_stop: bool,
}

impl MeetDetectSettings {
    pub fn defaults() -> Self {
        Self {
            meet_detect_enabled: true,
            meet_detect_mode: MODE_AUTOMATIC.to_string(),
            meet_auto_stop: true,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        match self.meet_detect_mode.as_str() {
            MODE_AUTOMATIC | MODE_ASK => Ok(()),
            other => Err(format!("Unknown meeting detection mode: {other}")),
        }
    }

    pub fn mode(&self) -> Mode {
        if self.meet_detect_mode == MODE_ASK {
            Mode::AskFirst
        } else {
            Mode::Automatic
        }
    }
}

pub async fn load_meet_detect_settings(pool: &SqlitePool) -> Result<MeetDetectSettings, String> {
    let row = sqlx::query(
        "SELECT meetDetectEnabled, meetDetectMode, meetAutoStop \
         FROM transcript_settings WHERE id = '1'",
    )
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;

    let Some(row) = row else {
        return Ok(MeetDetectSettings::defaults());
    };
    let mode: String = row.try_get("meetDetectMode").map_err(|e| e.to_string())?;
    let loaded = MeetDetectSettings {
        meet_detect_enabled: row.try_get::<i64, _>("meetDetectEnabled").map_err(|e| e.to_string())? != 0,
        meet_detect_mode: mode,
        meet_auto_stop: row.try_get::<i64, _>("meetAutoStop").map_err(|e| e.to_string())? != 0,
    };
    // A corrupt mode value falls back to the default instead of failing detection.
    Ok(if loaded.validate().is_ok() {
        loaded
    } else {
        MeetDetectSettings { meet_detect_mode: MODE_AUTOMATIC.to_string(), ..loaded }
    })
}

pub async fn save_meet_detect_settings(pool: &SqlitePool, s: &MeetDetectSettings) -> Result<(), String> {
    s.validate()?;
    // Legacy provider/model columns are NOT NULL: set on first insert, untouched on update.
    sqlx::query(
        r#"
        INSERT INTO transcript_settings
            (id, provider, model, meetDetectEnabled, meetDetectMode, meetAutoStop)
        VALUES ('1', $1, $2, $3, $4, $5)
        ON CONFLICT(id) DO UPDATE SET
            meetDetectEnabled = excluded.meetDetectEnabled,
            meetDetectMode = excluded.meetDetectMode,
            meetAutoStop = excluded.meetAutoStop
        "#,
    )
    .bind(crate::audio::transcription::engine_selection::PROVIDER_PARAKEET)
    .bind(crate::config::DEFAULT_PARAKEET_MODEL)
    .bind(s.meet_detect_enabled as i64)
    .bind(&s.meet_detect_mode)
    .bind(s.meet_auto_stop as i64)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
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
    async fn settings_round_trip_and_defaults() {
        let pool = pool().await;
        // No row yet.
        assert_eq!(load_meet_detect_settings(&pool).await.unwrap(), MeetDetectSettings::defaults());

        let s = MeetDetectSettings {
            meet_detect_enabled: false,
            meet_detect_mode: "ask".into(),
            meet_auto_stop: false,
        };
        save_meet_detect_settings(&pool, &s).await.unwrap();
        assert_eq!(load_meet_detect_settings(&pool).await.unwrap(), s);

        let s2 = MeetDetectSettings { meet_detect_enabled: true, ..s.clone() };
        save_meet_detect_settings(&pool, &s2).await.unwrap();
        assert_eq!(load_meet_detect_settings(&pool).await.unwrap(), s2);

        let bad = MeetDetectSettings { meet_detect_mode: "bogus".into(), ..s2 };
        assert!(save_meet_detect_settings(&pool, &bad).await.is_err());
    }

    #[tokio::test]
    async fn existing_row_gets_column_defaults() {
        let pool = pool().await;
        crate::database::repositories::setting::SettingsRepository::save_transcript_config(
            &pool, "parakeet", "m",
        )
        .await
        .unwrap();
        let d = load_meet_detect_settings(&pool).await.unwrap();
        assert_eq!(d, MeetDetectSettings::defaults());
        assert!(d.meet_detect_enabled && d.meet_auto_stop);
        assert_eq!(d.mode(), Mode::Automatic);
    }

    #[test]
    fn wire_format_is_camel_case() {
        let v = serde_json::to_value(MeetDetectSettings::defaults()).unwrap();
        assert_eq!(v["meetDetectEnabled"], true);
        assert_eq!(v["meetDetectMode"], "automatic");
        assert_eq!(v["meetAutoStop"], true);
    }
}
