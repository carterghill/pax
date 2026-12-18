#![doc(html_favicon_url = "https://ruma.dev/favicon.ico")]
#![doc(html_logo_url = "https://ruma.dev/images/logo.png")]
//! Types and traits for working with the [Matrix](https://matrix.org) protocol.
//!
//! This crate re-exports things from all of the other ruma crates so you don't
//! have to manually keep all the versions in sync.
//!
//! Which crates are re-exported can be configured through cargo features.
//!
//! > ⚠ Some details might be missing because rustdoc has trouble with re-exports so you may need
//! > to refer to other crates' documentations.
//!
//! > 🛈 For internal consistency, Ruma uses American spelling for variable names. Names may differ
//! > in the serialized representation, as the Matrix specification has a mix of British and
//! > American English.
//!
//! # API features
//!
//! Depending on which parts of Matrix are relevant to you, activate the following features:
//!
//! * `appservice-api` -- Application Service API.
//! * `client-api` -- Client-Server API.
//! * `federation-api` -- Server-Server (Federation) API.
//! * `identity-service-api` -- Identity Service API.
//! * `push-gateway-api` -- Push Gateway API.
//!
//! These features have `client`- and `server`-optimized variants that are enabled respectively
//! with the `-c` and `-s` suffixes. For example:
//!   * `client-api-c` -- The Client-Server API optimized for the client side.
//!   * `client-api-s` -- The Client-Server API optimized for the server side.
//!
//! # Compatibility features
//!
//! By default, the ruma crates are only able to handle strictly spec-compliant data and behaviour.
//! However, due to the fact that Matrix is federated, that it is used by various implementations
//! that might have different bugs, and that much of its data is immutable, they need to be able to
//! interoperate with data that might differ slightly from the specification.
//!
//! This is the role of the `compat-*` cargo features. They allow the crates be more tolerant of
//! external data and incoming requests for known and reasonable deviations from the spec, usually
//! for historical reasons. They however do not permit the ruma crates to generate data that is not
//! spec-compliant.
//!
//! Each cargo feature is documented briefly in the cargo manifest of the crate, and more thoroughly
//! where the feature applies.
//!
//! # Convenience features
//!
//! These features are only useful if you want to use a method that requires it:
//!
//! * `rand` -- Generate random identifiers.
//! * `markdown` -- Parse markdown to construct messages.
//! * `html` -- Parse HTML to sanitize it or navigate its tree.
//!   * `html-matrix` -- Enables the `matrix` feature of `ruma-html` to parse HTML elements data to
//!     typed data as suggested by the Matrix Specification.
//!
//! # Unstable features
//!
//! By using these features, you opt out of all semver guarantees Ruma otherwise provides:
//!
//! * `unstable-mscXXXX`, where `XXXX` is the MSC number -- Upcoming Matrix features that may be
//!   subject to change or removal.
//!
//! # Common features
//!
//! These submodules are usually activated by the API features when needed:
//!
//! * `api`
//! * `events`
//! * `signatures`
//!
//! # Compile-time `cfg` settings
//!
//! These settings are accepted at compile time to configure the generated code. They can be set as
//! `--cfg={key}={value}` using `RUSTFLAGS` or `.cargo/config.toml` (under `[build]` -> `rustflags =
//! ["..."]`). They can also be configured using an environment variable at compile time, which has
//! the benefit of not requiring to re-compile the whole dependency chain when their value is
//! changed.
//!
//! * `ruma_identifiers_storage` -- Choose the inner representation of `Owned*` wrapper types for
//!   identifiers. By default they use [`Box`], setting the value to `Arc` makes them use
//!   [`Arc`](std::sync::Arc). This can also be configured by setting the `RUMA_IDENTIFIERS_STORAGE`
//!   environment variable.
//! * `ruma_unstable_exhaustive_types` -- Most types in Ruma are marked as non-exhaustive to avoid
//!   breaking changes when new fields are added in the specification. This setting compiles all
//!   types as exhaustive. By enabling this feature you opt out of all semver guarantees Ruma
//!   otherwise provides. This can also be configured by setting the
//!   `RUMA_UNSTABLE_EXHAUSTIVE_TYPES` environment variable.

#![warn(missing_docs)]
#![cfg_attr(docsrs, feature(doc_cfg))]

#[cfg(feature = "events")]
#[doc(inline)]
pub use ruma_events as events;
#[cfg(feature = "html")]
#[doc(inline)]
pub use ruma_html as html;
#[cfg(feature = "signatures")]
#[doc(inline)]
pub use ruma_signatures as signatures;
#[cfg(feature = "state-res")]
#[doc(inline)]
pub use ruma_state_res as state_res;

/// (De)serializable types for various [Matrix APIs][apis] requests and responses and abstractions
/// for them.
///
/// [apis]: https://spec.matrix.org/latest/#matrix-apis
#[cfg(feature = "api")]
pub mod api {
    #[cfg(any(feature = "appservice-api-c", feature = "appservice-api-s"))]
    #[doc(inline)]
    pub use ruma_appservice_api as appservice;
    #[cfg(any(feature = "client-api-c", feature = "client-api-s"))]
    /// Client-server endpoints with sticky event support.
    pub mod client {
        pub use ruma_client_api::*;
        /// Room messages.
        pub mod message {
            pub use ruma_client_api::message::*;
            /// Send room messages, including sticky events.
            pub mod send_message_event {
                include!("send.rs");
            }
        }
        /// Synchronization.
        pub mod sync {
            /// Room and account updates.
            pub mod sync_events {
                pub use ruma_client_api::sync::sync_events::*;
                /// Preserve sticky events through the SDK's sync pass.
                pub mod v3 {
                    include!("sync.rs");
                }
            }
        }
    }
    // The metadata macro is `#[doc(hidden)]` by default to only show it in the `api` module
    // instead of at the root of `ruma_common`, so we need to explicitly inline it where we
    // want it.
    #[doc(inline)]
    pub use ruma_common::api::metadata;
    pub use ruma_common::api::*;
    #[cfg(any(feature = "federation-api-c", feature = "federation-api-s"))]
    #[doc(inline)]
    pub use ruma_federation_api as federation;
    #[cfg(any(feature = "identity-service-api-c", feature = "identity-service-api-s"))]
    #[doc(inline)]
    pub use ruma_identity_service_api as identity_service;
    #[cfg(any(feature = "push-gateway-api-c", feature = "push-gateway-api-s"))]
    #[doc(inline)]
    pub use ruma_push_gateway_api as push_gateway;
}

#[doc(no_inline)]
pub use assign::assign;
#[doc(no_inline)]
pub use js_int::{Int, UInt, int, uint};
#[doc(no_inline)]
pub use js_option::JsOption;
#[cfg(all(feature = "events", feature = "unstable-msc4334"))]
#[doc(no_inline)]
pub use language_tags::LanguageTag;
pub use ruma_common::*;
#[cfg(feature = "canonical-json")]
pub use ruma_common::{
    CanonicalJsonError, CanonicalJsonObject, CanonicalJsonValue, canonical_json,
};
pub use web_time as time;

/// New RTC endpoints used with the SDK's access token and refresh handling.
/// The path builder only knows Matrix versions up to the pinned Ruma release.
/// Callers separately verify the homeserver's raw v1.20 advertisement.
#[cfg(feature = "client-api-c")]
pub mod rtc {
    /// GET /_matrix/client/v1/rtc/transports
    pub mod transports {
        use ruma_common::{
            api::{auth_scheme::AccessToken, request, response},
            metadata,
        };
        metadata! {
            method: GET,
            rate_limited: true,
            authentication: AccessToken,
            history: { 1.0 => "/_matrix/client/v1/rtc/transports", }
        }
        /// Discover available transports.
        #[request(error = ruma_client_api::Error)]
        #[derive(Default)]
        pub struct Request {}
        /// Transports in server preference order.
        #[response(error = ruma_client_api::Error)]
        pub struct Response {
            /// Transport-specific settings.
            pub transports: Vec<serde_json::Value>,
        }
    }

    /// Manage a v1.20 delayed event.
    pub mod manage {
        use ruma_common::{
            api::{auth_scheme::AccessToken, request, response},
            metadata,
        };
        metadata! {
            method: POST,
            rate_limited: true,
            authentication: AccessToken,
            history: { 1.0 => "/_matrix/client/v1/delayed_events/{delay_id}/{action}", }
        }
        /// Restart, cancel or send a scheduled event.
        #[request(error = ruma_client_api::Error)]
        #[derive(Default)]
        pub struct Request {
            /// The server's identifier for the scheduled event.
            #[ruma_api(path)]
            pub delay_id: String,
            /// The operation to perform.
            #[ruma_api(path)]
            pub action: String,
        }
        /// Successful operation.
        #[response(error = ruma_client_api::Error)]
        pub struct Response {}
    }

    /// MSC4195 LiveKit authorization.
    pub mod token {
        use ruma_common::{
            api::{auth_scheme::AccessToken, request, response},
            metadata,
        };
        metadata! {
            method: POST,
            rate_limited: true,
            authentication: AccessToken,
            history: { 1.0 => "/_matrix/client/v1/rtc/livekit/get_token", }
        }
        /// Request a member-scoped JWT from the user's homeserver.
        #[request(error = ruma_client_api::Error)]
        #[derive(Default)]
        pub struct Request {
            /// LiveKit transport and MatrixRTC identifiers.
            #[ruma_api(body)]
            pub body: serde_json::Value,
        }
        /// LiveKit authorization.
        #[response(error = ruma_client_api::Error)]
        pub struct Response {
            /// Short-lived LiveKit credential.
            pub jwt: String,
        }
    }
}
