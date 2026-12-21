use super::{
    extract_message_display, AnySyncMessageLikeEvent, AnySyncTimelineEvent, HashMap, HashSet,
    MessageBatch, MessageDisplayExtract, MessageEditPayload, MessageInfo,
    OriginalSyncRoomMessageEvent, Relation, RoomMessageEventContent, SyncMessageLikeEvent,
    SyncRoomRedactionEvent,
};
use crate::types::{AppliedEdit, MessageReactionPayload};

pub(super) fn replacement(
    room_id: &str,
    event: &OriginalSyncRoomMessageEvent,
) -> Option<MessageEditPayload> {
    let Some(Relation::Replacement(repl)) = &event.content.relates_to else {
        return None;
    };
    if super::announcements::notice_edit(&event.content) {
        return None;
    }
    Some(MessageEditPayload {
        room_id: room_id.to_owned(),
        target_event_id: repl.event_id.to_string(),
        edit_event_id: event.event_id.to_string(),
        edit_timestamp: event.origin_server_ts.0.into(),
        sender: event.sender.to_string(),
        display: extract_message_display(&RoomMessageEventContent::from(repl.new_content.clone())),
    })
}

pub(super) fn bundled_edit(
    room_id: &str,
    event: &OriginalSyncRoomMessageEvent,
) -> Option<MessageEditPayload> {
    if event.content.msgtype() == super::announcements::SERVER {
        return None;
    }
    let edit = event.unsigned.relations.replace.as_deref()?;
    if edit.sender != event.sender {
        return None;
    }
    replacement(room_id, edit).filter(|edit| edit.target_event_id == event.event_id.as_str())
}

/// Collect first, then resolve. History, context and thread pages can each arrive
/// in either order, and a bundled edit can also appear as a standalone event.
#[derive(Default)]
pub(super) struct TimelineRelations {
    by_target: HashMap<(String, String), HashMap<String, MessageEditPayload>>,
    reactions: HashMap<String, MessageReactionPayload>,
    redacted: HashSet<String>,
}

impl TimelineRelations {
    /// An ignored moderator can still redact someone else's edit or reaction.
    pub(super) fn observe(
        &mut self,
        event: &AnySyncTimelineEvent,
        room_id: &str,
        own: &super::UserId,
        ignored: &super::IgnoredUserIds,
    ) {
        self.note_redaction(event);
        if let AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::Reaction(
            SyncMessageLikeEvent::Original(reaction),
        )) = event
        {
            if !ignored.contains(&reaction.sender) {
                self.reactions.entry(reaction.event_id.to_string())
                    .or_insert_with(|| super::reaction_payload(room_id, own, reaction));
            }
        }
    }

    fn note_redaction(&mut self, event: &AnySyncTimelineEvent) {
        match event {
            AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomRedaction(
                SyncRoomRedactionEvent::Original(ev),
            )) => {
                if let Some(id) = ev.content.redacts.as_ref().or(ev.redacts.as_ref()) {
                    self.redacted.insert(id.to_string());
                }
            }
            AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomMessage(
                SyncMessageLikeEvent::Redacted(ev),
            )) => {
                self.redacted.insert(ev.event_id.to_string());
            }
            AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::Sticker(
                SyncMessageLikeEvent::Redacted(ev),
            )) => {
                self.redacted.insert(ev.event_id.to_string());
            }
            AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::Reaction(
                SyncMessageLikeEvent::Redacted(ev),
            )) => {
                self.redacted.insert(ev.event_id.to_string());
            }
            _ => {}
        }
    }

    /// Returns true if this event is itself a replacement, never a timeline row.
    pub(super) fn collect(&mut self, room_id: &str, event: &OriginalSyncRoomMessageEvent) -> bool {
        let standalone = replacement(room_id, event);
        let is_edit = standalone.is_some();
        if let Some(edit) = standalone.or_else(|| bundled_edit(room_id, event)) {
            self.by_target
                .entry((edit.target_event_id.clone(), edit.sender.clone()))
                .or_default()
                .insert(edit.edit_event_id.clone(), edit);
        }
        is_edit
    }

    pub(super) fn resolve(
        &mut self,
        target: &str,
        sender: &str,
        original: MessageDisplayExtract,
    ) -> (MessageDisplayExtract, Option<Box<AppliedEdit>>) {
        let latest = self
            .by_target
            .get_mut(&(target.to_owned(), sender.to_owned()))
            .and_then(|edits| {
                let id = edits
                    .values()
                    .filter(|edit| !self.redacted.contains(&edit.edit_event_id))
                    .max_by_key(|edit| (edit.edit_timestamp, &edit.edit_event_id))?
                    .edit_event_id
                    .clone();
                edits.remove(&id)
            });
        let Some(edit) = latest else {
            return (original, None);
        };
        let applied = AppliedEdit {
            event_id: edit.edit_event_id,
            timestamp: edit.edit_timestamp,
            original,
        };
        (edit.display, Some(Box::new(applied)))
    }

    pub(super) fn finish(self, mut messages: Vec<MessageInfo>) -> MessageBatch {
        messages.retain(|m| !self.redacted.contains(&m.event_id));
        let edits = self
            .by_target
            .into_values()
            .flat_map(HashMap::into_values)
            .filter(|edit| {
                !self.redacted.contains(&edit.edit_event_id)
                    && !self.redacted.contains(&edit.target_event_id)
            })
            .collect();
        let reaction_events = self.reactions.into_values()
            .filter(|reaction| {
                !self.redacted.contains(&reaction.reaction_event_id)
                    && !self.redacted.contains(&reaction.target_event_id)
            })
            .collect();
        MessageBatch {
            messages,
            reaction_events,
            edits,
            redacted_event_ids: self.redacted.into_iter().collect(),
            prev_batch: None,
            latest_event_id: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use matrix_sdk::ruma::user_id;

    const USER: &str = "@alice:example.org";
    const ROOM: &str = "!room:example.org";

    fn edit(id: &str, ts: u64) -> Value {
        json!({
            "type":"m.room.message", "sender": USER, "event_id":id, "origin_server_ts":ts,
            "content": {
                "msgtype":"m.text","body":"fallback",
                "m.relates_to":{"rel_type":"m.replace","event_id":"$target"},
                "m.new_content":{"msgtype":"m.text","body":id}
            }
        })
    }

    fn original(bundle: Value) -> OriginalSyncRoomMessageEvent {
        serde_json::from_value(json!({
            "type":"m.room.message", "sender":USER,"event_id":"$target","origin_server_ts":1,
            "content":{"msgtype":"m.text","body":"original"},
            "unsigned":{"m.relations":{"m.replace":bundle}}
        }))
        .unwrap()
    }

    #[test]
    fn bundled_and_standalone_edits_use_server_order_and_keep_previous_versions() {
        for reverse in [false, true] {
            let mut edits = TimelineRelations::default();
            let mut events = vec![
                original(edit("$z", 3)),
                serde_json::from_value(edit("$a", 3)).unwrap(),
                serde_json::from_value(edit("$z", 3)).unwrap(),
                serde_json::from_value(edit("$old", 2)).unwrap(),
            ];
            if reverse {
                events.reverse();
            }
            for ev in events {
                edits.collect(ROOM, &ev);
            }
            let (display, applied) = edits.resolve(
                "$target",
                USER,
                MessageDisplayExtract {
                    body: "original".into(),
                    ..Default::default()
                },
            );
            assert_eq!(display.body, "$z");
            let applied = applied.unwrap();
            assert_eq!(applied.event_id, "$z");
            assert_eq!(applied.original.body, "original");
            let batch = edits.finish(vec![]);
            assert_eq!(batch.edits.len(), 2);
            let payload = serde_json::to_value(&batch.edits[0]).unwrap();
            assert_eq!(payload["body"], payload["editEventId"]);
            assert!(payload["editTimestamp"].is_number());
            assert_eq!(payload["roomId"], ROOM);
        }
    }

    #[test]
    fn redactions_before_or_after_replacements_exclude_them_from_display_and_history() {
        let mut edits = TimelineRelations::default();
        for (id, in_content) in [("$bundle", true), ("$late", false)] {
            let mut redaction = json!({"type":"m.room.redaction","sender":USER,"event_id":"$r",
                "origin_server_ts":1,"content":{}});
            if in_content {
                redaction["content"]["redacts"] = json!(id);
            } else {
                redaction["redacts"] = json!(id);
            }
            edits.note_redaction(&serde_json::from_value(redaction).unwrap());
        }
        edits.collect(ROOM, &original(edit("$bundle", 5)));
        for (id, ts) in [("$early", 2), ("$gone", 3), ("$late", 4)] {
            edits.collect(ROOM, &serde_json::from_value(edit(id, ts)).unwrap());
        }
        edits.note_redaction(
            &serde_json::from_value(json!({"type":"m.room.message","sender":USER,
            "event_id":"$gone","origin_server_ts":3,"content":{},"unsigned":{"redacted_because":{
                "type":"m.room.redaction","sender":USER,"event_id":"$r2","origin_server_ts":7,
                "content":{"redacts":"$gone"}}}}))
            .unwrap(),
        );
        let (display, _) = edits.resolve("$target", USER, Default::default());
        assert_eq!(display.body, "$early");
        let batch = edits.finish(vec![]);
        assert!(batch.edits.is_empty());
        assert_eq!(batch.redacted_event_ids.len(), 3);
    }

    #[test]
    fn ignored_moderator_redacting_an_edit_still_restores_the_original() {
        let moderator = matrix_sdk::ruma::user_id!("@mod:example.org");
        let event = serde_json::from_value(json!({
            "type":"m.room.redaction", "sender":moderator, "event_id":"$redact",
            "origin_server_ts":6, "content":{"redacts":"$bundle"}
        })).unwrap();
        let mut edits = TimelineRelations::default();
        let message = original(edit("$bundle", 5));
        edits.collect(ROOM, &message);
        edits.observe(&event, ROOM, user_id!("@alice:example.org"),
            &HashSet::from([moderator.to_owned()]));
        let (display, applied) =
            edits.resolve("$target", USER, extract_message_display(&message.content));
        assert_eq!(display.body, "original");
        assert!(applied.is_none());
        assert!(edits.finish(vec![]).edits.is_empty());
    }

    #[test]
    fn history_keeps_distinct_reaction_ids_without_the_target_and_honors_redactions() {
        let own = user_id!("@alice:example.org");
        let moderator = user_id!("@mod:example.org");
        let ignored = HashSet::from([moderator.to_owned()]);
        let reaction = |id: &str, sender: &str| json!({
            "type":"m.reaction", "sender":sender, "event_id":id, "origin_server_ts":8,
            "content":{"m.relates_to":{"rel_type":"m.annotation","event_id":"$target","key":"👍"}}
        });
        let redaction = json!({
            "type":"m.room.redaction", "sender":moderator, "event_id":"$redact",
            "origin_server_ts":1, "content":{"redacts":"$removed"}
        });
        let mut stripped = reaction("$stripped", USER);
        stripped["content"] = json!({});
        stripped["unsigned"] = json!({"redacted_because":redaction});
        let mut events = vec![
            reaction("$first", USER), reaction("$first", USER), reaction("$second", USER),
            reaction("$removed", USER), reaction("$ignored", moderator.as_str()),
            reaction("$stripped", USER), stripped, redaction,
        ];
        for _ in 0..2 {
            let mut relations = TimelineRelations::default();
            for event in &events {
                relations.observe(&serde_json::from_value(event.clone()).unwrap(), ROOM, own, &ignored);
            }
            let mut batch = relations.finish(vec![]);
            batch.reaction_events.sort_by(|a, b| a.reaction_event_id.cmp(&b.reaction_event_id));
            assert_eq!(batch.reaction_events.len(), 2);
            assert_eq!(batch.reaction_events[1].reaction_event_id, "$second");
            assert_eq!(batch.redacted_event_ids.len(), 2);
            let json = serde_json::to_value(batch).unwrap();
            assert_eq!(json["reactionEvents"][0], json!({
                "reactionEventId":"$first", "roomId":ROOM, "targetEventId":"$target",
                "sender":USER, "key":"👍", "isOwn":true,
            }));
            events.reverse();
        }
    }

    #[test]
    fn invalid_bundles_and_other_senders_cannot_replace_a_message() {
        let mut other = edit("$other", 5);
        other["sender"] = json!("@other:example.org");
        let mut wrong_target = edit("$wrong", 6);
        wrong_target["content"]["m.relates_to"]["event_id"] = json!("$elsewhere");
        assert!(bundled_edit(ROOM, &original(other.clone())).is_none());
        assert!(bundled_edit(ROOM, &original(wrong_target)).is_none());
        let mut edits = TimelineRelations::default();
        edits.collect(ROOM, &serde_json::from_value(other).unwrap());
        assert!(edits
            .resolve("$target", USER, Default::default())
            .1
            .is_none());
    }
}
