# Ruma compatibility layer

This is the MIT-licensed Ruma 0.14.1 facade with two endpoint definitions adapted from ruma-client-api 0.22.1. The remaining types come from the upstream crates. Pax pins this version through Cargo so matrix-sdk 0.16.1 continues to own Megolm encryption, token refresh, and the sole incremental sync stream.

- `src/sync.rs` captures the outer sticky metadata and out-of-timeline events for the duration of one sync.
- `src/send.rs` applies sticky or delayed scheduling to one explicit transaction after SDK encryption. Ordinary sends use the upstream response parser.
- `src/lib.rs` adds the transport, token and delayed-event management requests.

Remove the patch when the SDK provides equivalent stable send, sync and transport APIs. The MatrixRTC integration tests cover both encrypted and clear room requests.
