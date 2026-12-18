//! Best-effort desktop notifications over D-Bus (`org.freedesktop.Notifications`).
//!
//! Uses the existing `zbus` dependency rather than pulling in a separate
//! notification crate. Returns `Ok(false)` cleanly when no session bus or
//! notification service is present (such as headless containers).

use std::collections::HashMap;

/// Sends a single desktop notification with a 5-second timeout.
pub async fn send(title: &str, body: &str) -> Result<bool, String> {
    let conn = match zbus::Connection::session().await {
        Ok(c) => c,
        Err(_) => return Ok(false),
    };
    let hints: HashMap<&str, zbus::zvariant::Value<'_>> = HashMap::new();
    let actions: Vec<&str> = Vec::new();
    let res: Result<u32, zbus::Error> = conn
        .call_method(
            Some("org.freedesktop.Notifications"),
            "/org/freedesktop/Notifications",
            Some("org.freedesktop.Notifications"),
            "Notify",
            &(
                "Lamb Mail",
                0u32,
                "mail-unread",
                title,
                body,
                actions,
                hints,
                5000i32,
            ),
        )
        .await
        .and_then(|msg| msg.body().deserialize());
    match res {
        Ok(_) => Ok(true),
        Err(_) => Ok(false),
    }
}
