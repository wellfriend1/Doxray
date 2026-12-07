//! `src/lib/realtime.ts`: invalidation fan-out over Redis pub/sub, the
//! channel segment rule and a dedicated subscriber (RC3-15, RC2-18).
//! `Cache` keeps its connection private, so this module opens its own
//! publisher lazily.

use crate::AppState;
use redis::AsyncCommands;
use redis::aio::ConnectionManager;
use serde_json::{Map, Value, json};
use tokio::sync::OnceCell;

const PREFIX: &str = "wellfriend:realtime";

/// `safeSegment(value)`.
pub fn safe_segment(value: &str) -> String {
    let lowered = crate::js::trim(value).to_lowercase();
    let mut out = String::new();
    let mut in_run = false;
    for c in lowered.chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-' {
            out.push(c);
            in_run = false;
        } else if !in_run {
            out.push('_');
            in_run = true;
        }
    }
    crate::js::utf16_prefix(&out, 160).to_owned()
}

pub fn processing_user(user_id: &str) -> String {
    format!("{PREFIX}:processing:user:{}", safe_segment(user_id))
}

pub fn processing_guest(guest_id: &str) -> String {
    format!("{PREFIX}:processing:guest:{}", safe_segment(guest_id))
}

pub fn processing_workspace(organisation_id: &str, workspace_id: &str) -> String {
    format!(
        "{PREFIX}:processing:workspace:{}:{}",
        safe_segment(organisation_id),
        safe_segment(workspace_id)
    )
}

static PUBLISHER: OnceCell<Option<ConnectionManager>> = OnceCell::const_new();

async fn publisher(state: &AppState) -> Option<ConnectionManager> {
    PUBLISHER
        .get_or_init(|| async {
            let url = state.config.redis_url.as_deref()?;
            let client = redis::Client::open(url).ok()?;
            tokio::time::timeout(
                std::time::Duration::from_secs(3),
                ConnectionManager::new(client),
            )
            .await
            .ok()?
            .ok()
        })
        .await
        .clone()
}

/// `publishRealtime(channel, { type, entityId })`: failures are logged only.
pub async fn publish(state: &AppState, channel: &str, kind: &str, entity_id: Option<&str>) {
    let payload = json!({ "type": kind, "entityId": entity_id, "occurredAt": crate::time::iso(crate::time::now()) });
    let Some(mut connection) = publisher(state).await else {
        tracing::error!("[realtime] publish failed: redis unavailable");
        return;
    };
    let sent = tokio::time::timeout(
        std::time::Duration::from_millis(500),
        connection.publish::<_, _, i64>(channel, crate::js::stringify(&payload)),
    )
    .await;
    if !matches!(sent, Ok(Ok(_))) {
        tracing::error!("[realtime] publish failed");
    }
}

/// `publishRealtime(channel, event)` for an event built by the caller:
/// `{ ...event, occurredAt }` with `occurredAt` added when absent, keys in the
/// event's order. Failures are logged only.
pub async fn publish_event(state: &AppState, channel: &str, mut event: Map<String, Value>) {
    let stamped = event
        .get("occurredAt")
        .and_then(Value::as_str)
        .is_some_and(|value| !value.is_empty());
    if !stamped {
        event.insert(
            "occurredAt".into(),
            Value::String(crate::time::iso(crate::time::now())),
        );
    }
    let Some(mut connection) = publisher(state).await else {
        tracing::error!("[realtime] publish failed: redis unavailable");
        return;
    };
    let sent = tokio::time::timeout(
        std::time::Duration::from_millis(500),
        connection.publish::<_, _, i64>(channel, crate::js::stringify(&Value::Object(event))),
    )
    .await;
    if !matches!(sent, Ok(Ok(_))) {
        tracing::error!("[realtime] publish failed");
    }
}

/// A dedicated subscriber connection (`openRealtimeSubscription`).
pub async fn subscribe(
    state: &AppState,
    channels: &[String],
) -> Result<redis::aio::PubSub, String> {
    let url = state
        .config
        .redis_url
        .as_deref()
        .ok_or("redis is not configured")?;
    let client = redis::Client::open(url).map_err(|e| e.to_string())?;
    let mut pubsub =
        tokio::time::timeout(std::time::Duration::from_secs(3), client.get_async_pubsub())
            .await
            .map_err(|_| "redis subscribe timed out".to_owned())?
            .map_err(|e| e.to_string())?;
    let mut unique: Vec<&String> = Vec::new();
    for channel in channels.iter().filter(|c| !c.is_empty()) {
        if !unique.contains(&channel) {
            unique.push(channel);
        }
    }
    if !unique.is_empty() {
        pubsub.subscribe(unique).await.map_err(|e| e.to_string())?;
    }
    Ok(pubsub)
}

#[cfg(test)]
mod tests {
    use super::safe_segment;

    #[test]
    fn segments_are_sanitised() {
        assert_eq!(safe_segment(" User:ABC/../x "), "user_abc_x");
        assert_eq!(safe_segment("a b  c"), "a_b_c");
    }
}
