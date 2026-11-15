//! Screen Recording permission (needed to read other apps' window titles).

/// True when this process may read window titles (`CGPreflightScreenCaptureAccess`).
/// Never prompts.
#[cfg(target_os = "macos")]
pub fn screen_recording_permission() -> bool {
    core_graphics::access::ScreenCaptureAccess.preflight()
}

#[cfg(not(target_os = "macos"))]
pub fn screen_recording_permission() -> bool {
    false
}

/// Ask macOS for the permission (`CGRequestScreenCaptureAccess`). Shows the
/// system prompt the first time; afterwards the user must enable it in System
/// Settings, and the app usually needs a restart before titles appear.
#[cfg(target_os = "macos")]
pub fn request_screen_recording_permission() {
    let _ = core_graphics::access::ScreenCaptureAccess.request();
}

#[cfg(not(target_os = "macos"))]
pub fn request_screen_recording_permission() {}

/// Async wrapper for `screen_recording_permission`.
pub async fn screen_recording_permission_async() -> bool {
    tokio::task::spawn_blocking(screen_recording_permission)
        .await
        .unwrap_or(false)
}

/// Async wrapper for `request_screen_recording_permission`.
pub async fn request_screen_recording_permission_async() {
    let _ = tokio::task::spawn_blocking(request_screen_recording_permission).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Preflight only: never call the request function from tests (it opens a
    /// system prompt and registers the test binary).
    #[test]
    #[ignore]
    fn smoke_permission() {
        println!("permission smoke: screen_recording={}", screen_recording_permission());
    }
}
