//! Saved voices: embedding storage, voice profiles (named voices the app recognises in later
//! meetings) and the user's display name.
//!
//! Embeddings are stored as little-endian `f32` blobs (WeSpeaker ResNet34-LM: 256 values),
//! L2-normalised. A *voice profile* is a seconds-weighted average of every sample of that person's
//! voice the user has named; see [`merge_embeddings`].
//!
//! Every stored voice carries a `model` tag ([`EMBEDDING_MODEL_TAG`]). Voices saved by older
//! versions (CAM++, no tag) are not comparable with the current embeddings: they are never matched
//! and are listed as "needs re-learning"; naming the speaker again replaces them.

use super::models::EMBEDDING_MODEL_TAG;
use crate::state::AppState;
use chrono::Utc;
use serde::Serialize;
use sqlx::{SqliteConnection, SqlitePool};
use uuid::Uuid;

/// Label of the user's own lines until they choose a name.
pub const DEFAULT_USER_NAME: &str = "Me";
const USER_NAME_KEY: &str = "user_display_name";

/// L2-normalised copy of `v` (returned unchanged when its norm is zero).
pub fn normalized(v: &[f32]) -> Vec<f32> {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 0.0 && norm.is_finite() {
        v.iter().map(|x| x / norm).collect()
    } else {
        v.to_vec()
    }
}

/// Cosine similarity of two vectors (not assumed normalised); 0.0 when the lengths differ or a
/// vector is empty / all zeros.
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.is_empty() || a.len() != b.len() {
        return 0.0;
    }
    let (mut dot, mut na, mut nb) = (0.0f32, 0.0f32, 0.0f32);
    for (x, y) in a.iter().zip(b) {
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    let denom = (na * nb).sqrt();
    if denom > 0.0 && denom.is_finite() {
        dot / denom
    } else {
        0.0
    }
}

/// True when a stored voice was made by the embedding model the app uses now.
pub fn is_current_model(tag: Option<&str>) -> bool {
    tag == Some(EMBEDDING_MODEL_TAG)
}

pub fn encode_embedding(embedding: &[f32]) -> Vec<u8> {
    embedding.iter().flat_map(|v| v.to_le_bytes()).collect()
}

/// `None` for an empty blob or one whose length is not a multiple of 4.
pub fn decode_embedding(blob: &[u8]) -> Option<Vec<f32>> {
    if blob.is_empty() || blob.len() % 4 != 0 {
        return None;
    }
    Some(
        blob.chunks_exact(4)
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect(),
    )
}

/// Seconds-weighted average of two voice embeddings, L2-normalised. When the dimensions differ
/// (an incompatible model change) the newer sample `b` replaces `a`.
pub fn merge_embeddings(a: &[f32], a_seconds: f64, b: &[f32], b_seconds: f64) -> Vec<f32> {
    if a.len() != b.len() {
        return normalized(b);
    }
    let wa = a_seconds.max(1e-3) as f32;
    let wb = b_seconds.max(1e-3) as f32;
    let sum: Vec<f32> = a.iter().zip(b).map(|(x, y)| x * wa + y * wb).collect();
    normalized(&sum)
}

// ---------------------------------------------------------------------------------------------
// user display name
// ---------------------------------------------------------------------------------------------

fn display_name_from(row: Option<(String,)>) -> String {
    row.map(|(v,)| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| DEFAULT_USER_NAME.to_string())
}

pub async fn get_user_display_name_db(pool: &SqlitePool) -> Result<String, String> {
    let row: Option<(String,)> = sqlx::query_as("SELECT value FROM user_preferences WHERE key = ?")
        .bind(USER_NAME_KEY)
        .fetch_optional(pool)
        .await
        .map_err(|e| format!("Failed to read your name: {e}"))?;
    Ok(display_name_from(row))
}

/// [`get_user_display_name_db`] on a connection (for use inside a transaction).
pub(crate) async fn get_user_display_name_conn(conn: &mut SqliteConnection) -> Result<String, String> {
    let row: Option<(String,)> = sqlx::query_as("SELECT value FROM user_preferences WHERE key = ?")
        .bind(USER_NAME_KEY)
        .fetch_optional(conn)
        .await
        .map_err(|e| format!("Failed to read your name: {e}"))?;
    Ok(display_name_from(row))
}

pub(crate) async fn set_user_display_name_conn(
    conn: &mut SqliteConnection,
    name: &str,
) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Your name cannot be empty".to_string());
    }
    sqlx::query(
        "INSERT INTO user_preferences (key, value) VALUES (?, ?)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
    )
    .bind(USER_NAME_KEY)
    .bind(name)
    .execute(conn)
    .await
    .map_err(|e| format!("Failed to save your name: {e}"))?;
    Ok(())
}

pub async fn set_user_display_name_db(pool: &SqlitePool, name: &str) -> Result<(), String> {
    let mut conn = pool
        .acquire()
        .await
        .map_err(|e| format!("Failed to save your name: {e}"))?;
    set_user_display_name_conn(&mut conn, name).await
}

// ---------------------------------------------------------------------------------------------
// voice profiles
// ---------------------------------------------------------------------------------------------

/// A saved voice, for matching.
#[derive(Debug, Clone)]
pub struct StoredProfile {
    pub name: String,
    /// L2-normalised.
    pub embedding: Vec<f32>,
}

/// Every profile that can be matched: made by the current embedding model (old CAM++ profiles
/// are skipped, their vectors mean something else) and with a decodable embedding.
pub async fn load_profiles(pool: &SqlitePool) -> Result<Vec<StoredProfile>, String> {
    let rows: Vec<(String, Vec<u8>, Option<String>)> =
        sqlx::query_as("SELECT name, embedding, model FROM voice_profiles ORDER BY name")
            .fetch_all(pool)
            .await
            .map_err(|e| format!("Failed to read voice profiles: {e}"))?;
    Ok(rows
        .into_iter()
        .filter(|(_, _, model)| is_current_model(model.as_deref()))
        .filter_map(|(name, blob, _)| {
            decode_embedding(&blob).map(|e| StoredProfile { name, embedding: normalized(&e) })
        })
        .collect())
}

/// The profile whose voice is closest to `embedding`, if it is similar enough and clearly closer
/// than the runner-up: cosine similarity at least `min_similarity`, and ahead of the second-best
/// profile by at least `margin` (two similar voices are ambiguous, a wrong name is worse than none).
pub fn best_profile_match(
    embedding: &[f32],
    profiles: &[StoredProfile],
    min_similarity: f32,
    margin: f32,
) -> Option<usize> {
    let mut best: Option<(usize, f32)> = None;
    let mut second = f32::NEG_INFINITY;
    for (i, p) in profiles.iter().enumerate() {
        if p.embedding.len() != embedding.len() {
            continue;
        }
        let sim = cosine_similarity(embedding, &p.embedding);
        match best {
            Some((_, b)) if sim <= b => second = second.max(sim),
            Some((_, b)) => {
                second = b;
                best = Some((i, sim));
            }
            None => best = Some((i, sim)),
        }
    }
    let (index, sim) = best?;
    (sim >= min_similarity && sim - second >= margin).then_some(index)
}

/// Whether naming a speaker `name` may teach a voice profile. Generic labels ("Speaker 3",
/// "Other", the default "Me") are not names of a person: learning them would make every later
/// meeting's unknown voice match a profile called "Speaker 3".
pub fn is_learnable_profile_name(name: &str) -> bool {
    let name = name.trim().to_lowercase();
    if name.is_empty() || name == "other" || name == "me" {
        return false;
    }
    match name.strip_prefix("speaker ") {
        Some(rest) => !(!rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())),
        None => true,
    }
}

/// Adds a voice sample (made by the current model) to the profile called `name` (matched
/// ignoring case, so "alice" joins "Alice"): creates it, or merges into the existing one
/// (seconds-weighted average, re-normalised; `total_seconds` accumulates). An existing profile of
/// another model (the old CAM++ one) is replaced by the new sample instead of merged.
pub(crate) async fn upsert_profile(
    conn: &mut SqliteConnection,
    name: &str,
    embedding: &[f32],
    seconds: f64,
) -> Result<(), String> {
    let now = Utc::now().to_rfc3339();
    let existing: Option<(String, Vec<u8>, f64, Option<String>)> = sqlx::query_as(
        "SELECT id, embedding, total_seconds, model FROM voice_profiles WHERE name = ? COLLATE NOCASE",
    )
    .bind(name)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|e| format!("Failed to read the voice profile: {e}"))?;

    match existing {
        Some((id, blob, total, model)) => {
            let old = decode_embedding(&blob).filter(|_| is_current_model(model.as_deref()));
            let (merged, new_total) = match old {
                Some(old) => (merge_embeddings(&old, total, embedding, seconds), total + seconds.max(0.0)),
                None => (normalized(embedding), seconds.max(0.0)),
            };
            sqlx::query(
                "UPDATE voice_profiles SET embedding = ?, total_seconds = ?, model = ?, updated_at = ? WHERE id = ?",
            )
            .bind(encode_embedding(&merged))
            .bind(new_total)
            .bind(EMBEDDING_MODEL_TAG)
            .bind(&now)
            .bind(&id)
            .execute(&mut *conn)
            .await
            .map_err(|e| format!("Failed to update the voice profile: {e}"))?;
        }
        None => {
            sqlx::query(
                "INSERT INTO voice_profiles (id, name, embedding, total_seconds, model, created_at, updated_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(format!("voice-{}", Uuid::new_v4()))
            .bind(name)
            .bind(encode_embedding(&normalized(embedding)))
            .bind(seconds.max(0.0))
            .bind(EMBEDDING_MODEL_TAG)
            .bind(&now)
            .bind(&now)
            .execute(&mut *conn)
            .await
            .map_err(|e| format!("Failed to save the voice profile: {e}"))?;
        }
    }
    Ok(())
}

/// Renames the saved voice of `old` in a meeting to `new` and teaches the profile `new` that
/// voice. If the meeting already has a voice called `new` the two are merged. No-op when the
/// meeting has no stored voice for `old`.
pub(crate) async fn rename_meeting_voice(
    conn: &mut SqliteConnection,
    meeting_id: &str,
    old: &str,
    new: &str,
) -> Result<(), String> {
    if old == new {
        return Ok(());
    }
    let row: Option<(Vec<u8>, f64, Option<String>)> = sqlx::query_as(
        "SELECT embedding, total_seconds, model FROM meeting_speaker_voices WHERE meeting_id = ? AND speaker = ?",
    )
    .bind(meeting_id)
    .bind(old)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|e| format!("Failed to read the speaker's voice: {e}"))?;
    let Some((blob, seconds, model)) = row else {
        return Ok(());
    };
    let Some(embedding) = decode_embedding(&blob) else {
        return Ok(());
    };

    let target: Option<(Vec<u8>, f64, Option<String>)> = sqlx::query_as(
        "SELECT embedding, total_seconds, model FROM meeting_speaker_voices WHERE meeting_id = ? AND speaker = ?",
    )
    .bind(meeting_id)
    .bind(new)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|e| format!("Failed to read the speaker's voice: {e}"))?;
    // a voice of another model cannot be averaged with this one: it is simply replaced
    let target = target
        .filter(|(_, _, m)| m == &model)
        .and_then(|(b, s, _)| decode_embedding(&b).map(|e| (e, s)));
    match target {
        Some((other, other_seconds)) => {
            let merged = merge_embeddings(&other, other_seconds, &embedding, seconds);
            sqlx::query(
                "UPDATE meeting_speaker_voices SET embedding = ?, total_seconds = ?
                 WHERE meeting_id = ? AND speaker = ?",
            )
            .bind(encode_embedding(&merged))
            .bind(other_seconds + seconds)
            .bind(meeting_id)
            .bind(new)
            .execute(&mut *conn)
            .await
            .map_err(|e| format!("Failed to merge the speaker's voice: {e}"))?;
            sqlx::query("DELETE FROM meeting_speaker_voices WHERE meeting_id = ? AND speaker = ?")
                .bind(meeting_id)
                .bind(old)
                .execute(&mut *conn)
                .await
                .map_err(|e| format!("Failed to merge the speaker's voice: {e}"))?;
        }
        None => {
            sqlx::query(
                "DELETE FROM meeting_speaker_voices WHERE meeting_id = ? AND speaker = ?",
            )
            .bind(meeting_id)
            .bind(new)
            .execute(&mut *conn)
            .await
            .map_err(|e| format!("Failed to rename the speaker's voice: {e}"))?;
            sqlx::query(
                "UPDATE meeting_speaker_voices SET speaker = ? WHERE meeting_id = ? AND speaker = ?",
            )
            .bind(new)
            .bind(meeting_id)
            .bind(old)
            .execute(&mut *conn)
            .await
            .map_err(|e| format!("Failed to rename the speaker's voice: {e}"))?;
        }
    }
    if !is_learnable_profile_name(new) || !is_current_model(model.as_deref()) {
        // the meeting's voice was renamed, but no profile is taught: a generic name, or a voice
        // saved by the old embedding model (meaningless next to current voices)
        return Ok(());
    }
    upsert_profile(conn, new, &embedding, seconds).await
}

#[derive(Debug, Serialize, Clone, PartialEq)]
pub struct VoiceProfileInfo {
    pub id: String,
    pub name: String,
    pub total_seconds: f64,
    pub updated_at: Option<String>,
    /// Made by an older embedding model: kept in the list but never matched until the voice is
    /// learned again (name that speaker in a new meeting).
    pub needs_relearning: bool,
}

pub async fn list_profiles_db(pool: &SqlitePool) -> Result<Vec<VoiceProfileInfo>, String> {
    let rows: Vec<(String, String, f64, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT id, name, total_seconds, updated_at, model FROM voice_profiles ORDER BY name COLLATE NOCASE",
    )
    .fetch_all(pool)
    .await
    .map_err(|e| format!("Failed to read voice profiles: {e}"))?;
    Ok(rows
        .into_iter()
        .map(|(id, name, total_seconds, updated_at, model)| VoiceProfileInfo {
            id,
            name,
            total_seconds,
            updated_at,
            needs_relearning: !is_current_model(model.as_deref()),
        })
        .collect())
}

pub async fn rename_profile_db(pool: &SqlitePool, id: &str, new_name: &str) -> Result<(), String> {
    let new_name = new_name.trim();
    if new_name.is_empty() {
        return Err("The name cannot be empty".to_string());
    }
    let duplicate: Option<(String,)> = sqlx::query_as(
        "SELECT id FROM voice_profiles WHERE name = ? COLLATE NOCASE AND id <> ?",
    )
    .bind(new_name)
    .bind(id)
    .fetch_optional(pool)
    .await
    .map_err(|e| format!("Failed to rename the voice: {e}"))?;
    if duplicate.is_some() {
        return Err(format!("A saved voice named \"{new_name}\" already exists"));
    }
    let done = sqlx::query("UPDATE voice_profiles SET name = ?, updated_at = ? WHERE id = ?")
        .bind(new_name)
        .bind(Utc::now().to_rfc3339())
        .bind(id)
        .execute(pool)
        .await
        .map_err(|e| format!("Failed to rename the voice: {e}"))?;
    if done.rows_affected() == 0 {
        return Err("That saved voice no longer exists".to_string());
    }
    Ok(())
}

pub async fn delete_profile_db(pool: &SqlitePool, id: &str) -> Result<(), String> {
    sqlx::query("DELETE FROM voice_profiles WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await
        .map_err(|e| format!("Failed to delete the voice: {e}"))?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Tauri commands
// ---------------------------------------------------------------------------------------------

/// How the user's own lines are labelled ("Me" until changed).
#[tauri::command]
pub async fn get_user_display_name(state: tauri::State<'_, AppState>) -> Result<String, String> {
    get_user_display_name_db(state.db_manager.pool()).await
}

#[tauri::command]
pub async fn set_user_display_name(
    state: tauri::State<'_, AppState>,
    name: String,
) -> Result<(), String> {
    set_user_display_name_db(state.db_manager.pool(), &name).await
}

#[tauri::command]
pub async fn list_voice_profiles(
    state: tauri::State<'_, AppState>,
) -> Result<Vec<VoiceProfileInfo>, String> {
    list_profiles_db(state.db_manager.pool()).await
}

#[tauri::command]
pub async fn rename_voice_profile(
    state: tauri::State<'_, AppState>,
    id: String,
    new_name: String,
) -> Result<(), String> {
    rename_profile_db(state.db_manager.pool(), &id, &new_name).await
}

#[tauri::command]
pub async fn delete_voice_profile(
    state: tauri::State<'_, AppState>,
    id: String,
) -> Result<(), String> {
    delete_profile_db(state.db_manager.pool(), &id).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embeddings_round_trip_through_blobs() {
        let e = vec![0.5f32, -0.25, 1.0e-3, 0.0];
        assert_eq!(decode_embedding(&encode_embedding(&e)).unwrap(), e);
        assert!(decode_embedding(&[]).is_none());
        assert!(decode_embedding(&[1, 2, 3]).is_none());
    }

    #[test]
    fn merge_is_seconds_weighted_and_normalised() {
        // 30 s of x and 10 s of y -> three parts x to one part y
        let m = merge_embeddings(&[1.0, 0.0], 30.0, &[0.0, 1.0], 10.0);
        let norm = m.iter().map(|v| v * v).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-6);
        assert!((m[0] / m[1] - 3.0).abs() < 1e-4, "{m:?}");
        // mismatched dimensions: the new sample wins
        assert_eq!(merge_embeddings(&[1.0], 5.0, &[0.0, 2.0], 1.0), vec![0.0, 1.0]);
    }

    #[test]
    fn generic_labels_are_not_learnable_profile_names() {
        for bad in ["Speaker 2", "speaker 10", " SPEAKER 3 ", "Other", "other", "Me", "ME", "", "  "] {
            assert!(!is_learnable_profile_name(bad), "{bad:?}");
        }
        for good in ["Alice", "Speaker", "Speaker Bob", "Speaker 2b", "Meena", "Other Alice", "Mel"] {
            assert!(is_learnable_profile_name(good), "{good:?}");
        }
    }

    async fn pool() -> SqlitePool {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        sqlx::query("INSERT INTO meetings (id, title, created_at, updated_at) VALUES ('m1', 't', 'd', 'd')")
            .execute(&pool)
            .await
            .unwrap();
        pool
    }

    #[tokio::test]
    async fn profile_names_match_ignoring_case_when_upserting() {
        let pool = pool().await;
        let mut conn = pool.acquire().await.unwrap();
        upsert_profile(&mut conn, "Alice", &[1.0, 0.0], 10.0).await.unwrap();
        upsert_profile(&mut conn, "alice", &[1.0, 0.0], 5.0).await.unwrap();
        upsert_profile(&mut conn, "ALICE", &[1.0, 0.0], 5.0).await.unwrap();
        drop(conn);
        let profiles = list_profiles_db(&pool).await.unwrap();
        assert_eq!(profiles.len(), 1, "{profiles:?}");
        assert_eq!((profiles[0].name.as_str(), profiles[0].total_seconds), ("Alice", 20.0));
    }

    #[tokio::test]
    async fn generic_names_rename_the_meeting_voice_but_teach_no_profile() {
        let pool = pool().await;
        for (speaker, new) in [("Speaker 2", "Speaker 7"), ("Speaker 3", "Other"), ("Speaker 4", "me")] {
            sqlx::query("INSERT INTO meeting_speaker_voices (meeting_id, speaker, embedding, total_seconds, model) VALUES ('m1', ?, ?, 4.0, ?)")
                .bind(speaker)
                .bind(encode_embedding(&[1.0, 0.0]))
                .bind(EMBEDDING_MODEL_TAG)
                .execute(&pool)
                .await
                .unwrap();
            let mut conn = pool.acquire().await.unwrap();
            rename_meeting_voice(&mut conn, "m1", speaker, new).await.unwrap();
            drop(conn);
            let (n,): (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM meeting_speaker_voices WHERE meeting_id = 'm1' AND speaker = ?",
            )
            .bind(new)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(n, 1, "the meeting's voice still follows the rename to {new:?}");
        }
        assert!(list_profiles_db(&pool).await.unwrap().is_empty());
    }

    fn profile(name: &str, v: &[f32]) -> StoredProfile {
        StoredProfile { name: name.to_string(), embedding: normalized(v) }
    }

    #[test]
    fn cosine_similarity_cases() {
        assert!((cosine_similarity(&[1.0, 0.0], &[1.0, 0.0]) - 1.0).abs() < 1e-6);
        assert!(cosine_similarity(&[1.0, 0.0], &[0.0, 1.0]).abs() < 1e-6);
        assert!((cosine_similarity(&[2.0, 0.0], &[-3.0, 0.0]) + 1.0).abs() < 1e-6);
        // different lengths, empty and zero vectors never match
        assert_eq!(cosine_similarity(&[1.0], &[1.0, 0.0]), 0.0);
        assert_eq!(cosine_similarity(&[], &[]), 0.0);
        assert_eq!(cosine_similarity(&[0.0, 0.0], &[1.0, 0.0]), 0.0);
    }

    #[test]
    fn only_the_current_model_tag_counts() {
        assert!(is_current_model(Some(EMBEDDING_MODEL_TAG)));
        assert!(!is_current_model(None)); // saved by the old CAM++ model
        assert!(!is_current_model(Some("campplus")));
    }

    #[test]
    fn best_match_needs_the_similarity_and_a_margin_over_the_runner_up() {
        let alice = profile("Alice", &[1.0, 0.0, 0.0]);
        let bob = profile("Bob", &[0.0, 1.0, 0.0]);
        let profiles = [alice, bob];
        // clearly Alice
        assert_eq!(best_profile_match(&[1.0, 0.1, 0.0], &profiles, 0.65, 0.05), Some(0));
        // too far from both
        assert_eq!(best_profile_match(&[0.5, 0.0, 1.0], &profiles, 0.65, 0.05), None);
        // halfway between Alice and Bob: similar enough to each, but ambiguous
        assert_eq!(best_profile_match(&[1.0, 1.0, 0.0], &profiles, 0.6, 0.05), None);
        // a lone profile has no runner-up
        assert_eq!(best_profile_match(&[1.0, 0.0, 0.0], &profiles[..1], 0.65, 0.5), Some(0));
        // profiles of another dimension are ignored; no profiles, no match
        assert_eq!(best_profile_match(&[1.0, 0.0], &profiles, 0.1, 0.0), None);
        assert_eq!(best_profile_match(&[1.0, 0.0, 0.0], &[], 0.1, 0.0), None);
    }

    #[tokio::test]
    async fn old_model_profiles_are_listed_but_never_matched_and_are_replaced_when_learned_again() {
        let pool = pool().await;
        // an old CAM++ profile (no model tag, 512 values) and a current one
        sqlx::query("INSERT INTO voice_profiles (id, name, embedding, total_seconds) VALUES ('old', 'Alice', ?, 300.0)")
            .bind(encode_embedding(&vec![0.05f32; 512]))
            .execute(&pool)
            .await
            .unwrap();
        let mut conn = pool.acquire().await.unwrap();
        upsert_profile(&mut conn, "Bob", &[1.0, 0.0], 20.0).await.unwrap();
        drop(conn);

        let loaded = load_profiles(&pool).await.unwrap();
        assert_eq!(loaded.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), vec!["Bob"]);
        let listed = list_profiles_db(&pool).await.unwrap();
        assert_eq!(listed.len(), 2);
        assert!(listed[0].name == "Alice" && listed[0].needs_relearning);
        assert!(listed[1].name == "Bob" && !listed[1].needs_relearning);

        // teaching Alice again replaces the old voice (no averaging with the CAM++ vector)
        let mut conn = pool.acquire().await.unwrap();
        upsert_profile(&mut conn, "Alice", &[0.0, 1.0], 8.0).await.unwrap();
        drop(conn);
        let listed = list_profiles_db(&pool).await.unwrap();
        assert!(listed.iter().all(|p| !p.needs_relearning));
        assert_eq!(listed[0].total_seconds, 8.0);
        let loaded = load_profiles(&pool).await.unwrap();
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].embedding, vec![0.0, 1.0]);
    }

    #[tokio::test]
    async fn renaming_an_old_model_meeting_voice_teaches_no_profile() {
        let pool = pool().await;
        sqlx::query("INSERT INTO meeting_speaker_voices (meeting_id, speaker, embedding, total_seconds) VALUES ('m1', 'Speaker 2', ?, 9.0)")
            .bind(encode_embedding(&vec![0.1f32; 512]))
            .execute(&pool)
            .await
            .unwrap();
        let mut conn = pool.acquire().await.unwrap();
        rename_meeting_voice(&mut conn, "m1", "Speaker 2", "Alice").await.unwrap();
        drop(conn);
        // the voice follows the rename, but no CAM++ vector became a profile
        let (n,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM meeting_speaker_voices WHERE speaker = 'Alice'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(n, 1);
        assert!(list_profiles_db(&pool).await.unwrap().is_empty());
    }
}
