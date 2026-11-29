use std::future::Future;

use matrix_sdk::event_handler::{EventHandler, EventHandlerDropGuard, SyncEvent};
use matrix_sdk::Client;
use serde::de::DeserializeOwned;
use tokio::task::JoinHandle;

/// Matrix keeps handlers on the client across polls. Scope these registrations to
/// one polling task so recovery can restart sync on the same client.
pub(super) struct SyncHandlers {
    pub(super) client: Client,
    guards: Vec<EventHandlerDropGuard>,
}

impl SyncHandlers {
    pub(super) fn new(client: &Client) -> Self {
        Self {
            client: client.clone(),
            guards: Vec::new(),
        }
    }

    pub(super) fn add<Ev, Ctx>(&mut self, handler: impl EventHandler<Ev, Ctx>)
    where
        Ev: SyncEvent + DeserializeOwned + Send + 'static,
    {
        let handle = self.client.add_event_handler(handler);
        self.guards
            .push(self.client.event_handler_drop_guard(handle));
    }

    pub(super) fn spawn(self, poll: impl Future<Output = ()> + Send + 'static) -> JoinHandle<()> {
        tokio::spawn(async move {
            let _handlers = self;
            poll.await;
        })
    }
}
