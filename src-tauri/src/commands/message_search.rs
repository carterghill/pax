use super::{get_client, messages::build_message_infos_from_timeline_events, resolve_room};
use crate::{types::MessageBatch, AppState};
use matrix_sdk::ruma::{
    api::client::search::search_events::v3::{Criteria, OrderBy, SearchKeys},
    events::AnyTimelineEvent,
    serde::Raw,
    UserId,
};
use matrix_sdk::{deserialized_responses::TimelineEvent, Room};
use serde::Deserialize;
use std::sync::Arc;
use tauri::State;

// Context and rank are optional. Accept hits from servers that return just the event.
#[derive(Deserialize)]
struct Hit {
    result: Option<Raw<AnyTimelineEvent>>,
}

#[derive(Default, Deserialize)]
struct Page {
    #[serde(default)]
    results: Vec<Hit>,
    next_batch: Option<String>,
}

#[derive(Deserialize)]
struct SearchCategories {
    #[serde(default)]
    room_events: Page,
}

#[derive(Deserialize)]
struct SearchResponse {
    search_categories: SearchCategories,
}

#[tauri::command]
pub async fn search_room_messages(
    state: State<'_, Arc<AppState>>,
    room_id: String,
    term: String,
    sender: Option<String>,
    next_batch: Option<String>,
) -> Result<Option<MessageBatch>, String> {
    let client = get_client(&state).await?;
    let room = resolve_room(&client, &room_id)?;
    let Some((events, next)) = search_events(&room, term, sender, next_batch).await? else {
        return Ok(None);
    };
    let ignored = state.ignored_users.users(&client).await;
    let messages =
        build_message_infos_from_timeline_events(&room, events, &state.avatars, &ignored).await?;
    Ok(Some(MessageBatch {
        messages,
        prev_batch: next,
        latest_event_id: None,
    }))
}

async fn search_events(
    room: &Room,
    term: String,
    sender: Option<String>,
    next_batch: Option<String>,
) -> Result<Option<(Vec<TimelineEvent>, Option<String>)>, String> {
    // Never send the search text to a homeserver unless encryption is known to be off.
    let encryption = room
        .latest_encryption_state()
        .await
        .map_err(|e| e.to_string())?;
    if encryption.is_encrypted() || encryption.is_unknown() || term.trim().is_empty() {
        return Ok(None);
    }
    let mut criteria = Criteria::new(term);
    criteria.keys = Some(vec![SearchKeys::ContentBody]);
    criteria.filter.rooms = Some(vec![room.room_id().to_owned()]);
    criteria.filter.types = Some(vec!["m.room.message".into()]);
    criteria.filter.limit = Some(30u32.into());
    criteria.filter.senders = sender
        .map(UserId::parse)
        .transpose()
        .map_err(|e| e.to_string())?
        .map(|id| vec![id]);
    criteria.order_by = Some(OrderBy::Recent);
    criteria.event_context.before_limit = 0u32.into();
    criteria.event_context.after_limit = 0u32.into();
    let client = room.client();
    let url = format!(
        "{}/_matrix/client/v3/search",
        client.homeserver().as_str().trim_end_matches('/')
    );
    let mut request = client
        .http_client()
        .raw()
        .post(url)
        .bearer_auth(client.access_token().ok_or("Not signed in")?)
        .json(&serde_json::json!({"search_categories": {"room_events": criteria}}));
    if let Some(token) = next_batch {
        request = request.query(&[("next_batch", token)]);
    }
    let page = request
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| e.to_string())?
        .json::<SearchResponse>()
        .await
        .map_err(|e| e.to_string())?
        .search_categories
        .room_events;
    let events = page
        .results
        .into_iter()
        .filter_map(|hit| {
            let raw = hit.result?;
            let source = raw.get_field::<String>("room_id").ok()??;
            (source == room.room_id().as_str()).then(|| TimelineEvent::from_plaintext(raw.cast()))
        })
        .collect();
    Ok(Some((events, page.next_batch)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::{
        auth::SavedSession,
        pax_auth::tests::{client, Server, TestDir, USER},
    };
    use matrix_sdk::ruma::room_id;
    use serde_json::json;

    #[tokio::test]
    async fn room_search_scopes_requests_and_keeps_encrypted_queries_local() {
        let server = Server::start().await;
        let room = room_id!("!public:example.org");
        let encrypted = room_id!("!private:example.org");
        let alice = json!({"type":"m.room.member","state_key":USER,"sender":USER,"event_id":"$me",
            "origin_server_ts":1,"content":{"membership":"join"}});
        let encryption = json!({"type":"m.room.encryption","state_key":"","sender":USER,"event_id":"$enc",
            "origin_server_ts":2,"content":{"algorithm":"m.megolm.v1.aes-sha2"}});
        let msg = |room_id: &str, event_id: &str| {
            json!({"result":{"room_id":room_id,"event_id":event_id,
            "type":"m.room.message","sender":USER,"origin_server_ts":3,"content":{"msgtype":"m.text","body":"budget"}}})
        };
        {
            let mut state = server.state.lock().unwrap();
            state.route_overrides.insert(
                ("GET".into(), "/_matrix/client/v3/sync".into()),
                (
                    200,
                    json!({"next_batch":"s1","rooms":{"join":{
                        room.as_str():{"state":{"events":[alice]}},
                        encrypted.as_str():{"state":{"events":[alice,encryption]}}
                    }}}),
                ),
            );
            state.route_overrides.insert(
                ("POST".into(), "/_matrix/client/v3/search".into()),
                (
                    200,
                    json!({"search_categories":{"room_events":{"next_batch":"more","results":[
                    msg(room.as_str(), "$match"), msg(encrypted.as_str(), "$elsewhere")]}}}),
                ),
            );
        }
        let dir = TestDir::new();
        let sdk = client(
            &server.home,
            &dir.0,
            SavedSession {
                user_id: USER.into(),
                device_id: "ONE".into(),
                access_token: "one".into(),
                refresh_token: None,
            },
        )
        .await;
        assert!(search_events(
            &sdk.get_room(encrypted).unwrap(),
            "private words".into(),
            None,
            None
        )
        .await
        .unwrap()
        .is_none());
        let (hits, next) = search_events(
            &sdk.get_room(room).unwrap(),
            "budget".into(),
            Some(USER.into()),
            Some("previous".into()),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].event_id().unwrap().as_str(), "$match");
        assert_eq!(next.as_deref(), Some("more"));
        let state = server.state.lock().unwrap();
        let requests: Vec<_> = state
            .requests
            .iter()
            .filter(|(_, path, _)| path.contains("/search"))
            .collect();
        assert_eq!(requests.len(), 1);
        let criteria = &requests[0].2["search_categories"]["room_events"];
        assert_eq!(criteria["search_term"], "budget");
        assert_eq!(criteria["keys"], json!(["content.body"]));
        assert_eq!(criteria["filter"]["rooms"], json!([room]));
        assert_eq!(criteria["filter"]["senders"], json!([USER]));
    }
}
