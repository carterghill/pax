pub mod v3 {
    //! `/v3/` ([spec])
    //!
    //! [spec]: https://spec.matrix.org/latest/client-server-api/#put_matrixclientv3roomsroomidsendeventtypetxnid

    use ruma_common::{
        MilliSecondsSinceUnixEpoch, OwnedEventId, OwnedRoomId, OwnedTransactionId,
        api::{
            EndpointError, IncomingResponse, auth_scheme::AccessToken,
            error::FromHttpResponseError, request,
        },
        metadata,
        serde::Raw,
    };
    use ruma_events::{AnyMessageLikeEventContent, MessageLikeEventContent, MessageLikeEventType};
    use serde_json::value::to_raw_value as to_raw_json_value;

    metadata! {
        method: PUT,
        rate_limited: false,
        authentication: AccessToken,
        history: {
            1.0 => "/_matrix/client/r0/rooms/{room_id}/{operation}/{event_type}/{txn_id}",
            1.1 => "/_matrix/client/v3/rooms/{room_id}/{operation}/{event_type}/{txn_id}",
        }
    }

    /// Request type for the `create_message_event` endpoint.
    #[request(error = ruma_client_api::Error)]
    pub struct Request {
        /// The room to send the event to.
        #[ruma_api(path)]
        pub room_id: OwnedRoomId,

        /// Either a standard send or a v1.20 delayed send.
        #[ruma_api(path)]
        pub operation: String,

        /// The type of event to send.
        #[ruma_api(path)]
        pub event_type: MessageLikeEventType,

        /// The transaction ID for this event.
        ///
        /// Clients should generate a unique ID across requests within the
        /// same session. A session is identified by an access token, and
        /// persists when the [access token is refreshed].
        ///
        /// It will be used by the server to ensure idempotency of requests.
        ///
        /// [access token is refreshed]: https://spec.matrix.org/latest/client-server-api/#refreshing-access-tokens
        #[ruma_api(path)]
        pub txn_id: OwnedTransactionId,

        /// The event content to send.
        #[ruma_api(body)]
        pub body: Raw<AnyMessageLikeEventContent>,

        /// Timestamp to use for the `origin_server_ts` of the event.
        ///
        /// This is called [timestamp massaging] and can only be used by Appservices.
        ///
        /// Note that this does not change the position of the event in the timeline.
        ///
        /// [timestamp massaging]: https://spec.matrix.org/latest/application-service-api/#timestamp-massaging
        #[ruma_api(query)]
        #[serde(skip_serializing_if = "Option::is_none", rename = "ts")]
        pub timestamp: Option<MilliSecondsSinceUnixEpoch>,

        /// Duration of a sticky message in milliseconds.
        #[ruma_api(query)]
        #[serde(skip_serializing_if = "Option::is_none")]
        pub sticky_duration_ms: Option<u64>,
    }

    /// Response type for the `create_message_event` endpoint.
    #[derive(Debug, Clone)]
    pub struct Response {
        /// A unique identifier for an immediate send.
        pub event_id: OwnedEventId,
        scheduled: Option<String>,
    }

    // The SDK logs an event ID for every send. Delayed sends only have a
    // delay ID, so keep the log marker private to the scoped adapter below.
    impl IncomingResponse for Response {
        type EndpointError = ruma_client_api::Error;

        fn try_from_http_response<T: AsRef<[u8]>>(
            response: http::Response<T>,
        ) -> Result<Self, FromHttpResponseError<Self::EndpointError>> {
            if DELAY.try_with(|_| ()).is_err() {
                return ruma_client_api::message::send_message_event::v3::Response::try_from_http_response(response)
                    .map(|r| Self::new(r.event_id));
            }
            if response.status().as_u16() >= 400 {
                return Err(FromHttpResponseError::Server(
                    Self::EndpointError::from_http_response(response),
                ));
            }
            #[derive(serde::Deserialize)]
            struct Scheduled {
                delay_id: String,
            }
            let result: Scheduled = serde_json::from_slice(response.body().as_ref())?;
            Ok(Self {
                event_id: ruma_common::event_id!("$scheduled").to_owned(),
                scheduled: Some(result.delay_id),
            })
        }
    }

    impl Request {
        /// Creates a new `Request` with the given room id, transaction id and event content.
        ///
        /// # Errors
        ///
        /// Since `Request` stores the request body in serialized form, this function can fail if
        /// `T`s [`Serialize`][serde::Serialize] implementation can fail.
        pub fn new<T>(
            room_id: OwnedRoomId,
            txn_id: OwnedTransactionId,
            content: &T,
        ) -> serde_json::Result<Self>
        where
            T: MessageLikeEventContent,
        {
            Ok(Self {
                room_id,
                operation: "send".into(),
                txn_id,
                event_type: content.event_type(),
                body: Raw::from_json(to_raw_json_value(content)?),
                timestamp: None,
                sticky_duration_ms: None,
            })
        }

        /// Creates a new `Request` with the given room id, transaction id, event type and raw event
        /// content.
        pub fn new_raw(
            room_id: OwnedRoomId,
            txn_id: OwnedTransactionId,
            event_type: MessageLikeEventType,
            body: Raw<AnyMessageLikeEventContent>,
        ) -> Self {
            let sticky_duration_ms = STICKY
                .try_with(|(id, duration)| (txn_id == *id).then_some(*duration))
                .ok()
                .flatten();
            if let Some((delay, sticky)) = DELAY
                .try_with(|(txn, delay, sticky)| (txn == &txn_id).then_some((*delay, *sticky)))
                .ok()
                .flatten()
            {
                // The SDK has already encrypted the content when appropriate.
                // Only the scheduling envelope is outside that encryption.
                let envelope = serde_json::json!({
                    "delay_ms": delay, "sticky_duration_ms": sticky, "content": body
                });
                let body = Raw::from_json(to_raw_json_value(&envelope).expect("JSON value"));
                return Self {
                    room_id,
                    operation: "delayed_event".into(),
                    event_type,
                    txn_id,
                    body,
                    timestamp: None,
                    sticky_duration_ms: None,
                };
            }
            Self {
                room_id,
                operation: "send".into(),
                event_type,
                txn_id,
                body,
                timestamp: None,
                sticky_duration_ms,
            }
        }
    }

    impl Response {
        /// Creates a new `Response` with the given event id.
        pub fn new(event_id: OwnedEventId) -> Self {
            Self {
                event_id,
                scheduled: None,
            }
        }
    }

    tokio::task_local! {
        static STICKY: (OwnedTransactionId, u64);
    }

    tokio::task_local! {
        static DELAY: (OwnedTransactionId, u64, u64);
    }

    /// Schedule an SDK-encrypted sticky event. Only return the delay ID.
    pub async fn delayed<F, E>(
        txn: OwnedTransactionId,
        delay: u64,
        sticky: u64,
        send: F,
    ) -> Result<Option<String>, E>
    where
        F: IntoFuture<Output = Result<Response, E>>,
    {
        DELAY
            .scope((txn, delay, sticky), send.into_future())
            .await
            .map(|r| r.scheduled)
    }

    /// Apply a sticky duration to one transaction, including after SDK encryption.
    pub async fn sticky<F: IntoFuture>(
        txn: OwnedTransactionId,
        duration: u64,
        send: F,
    ) -> F::Output {
        STICKY.scope((txn, duration), send.into_future()).await
    }
}
