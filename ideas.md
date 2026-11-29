# Ideas

## Start encrypted video playback before the full download

Matrix currently gives the recipient one integrity hash for the entire encrypted attachment. On a first view, Pax must download the whole video to verify it before playback.

Keep the standard Matrix video attachment and its whole-file hash. A sending Pax client could also authenticate an ordered list of ciphertext chunk hashes, the chunk size, and the total length through the encrypted room message. A receiving Pax client could fetch the ranges needed for playback or seeking, verify each chunk before decrypting and playing it, and keep bulk video data out of command IPC. Other clients could use the standard attachment. Videos sent without chunk metadata would keep whole-file verification.

Questions for later include how to reference a large hash list within Matrix event size limits, which media servers support range requests, and which video formats Pax can play progressively on each platform. [Matrix encrypted attachments](https://spec.matrix.org/v1.16/client-server-api/#sending-encrypted-attachments)
